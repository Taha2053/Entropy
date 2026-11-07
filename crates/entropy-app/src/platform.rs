// SPDX-License-Identifier: AGPL-3.0-or-later
//! Desktop-facing integration isolated from the processing core.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use entropy_core::jobs::{JobResult, JobStatus};
use gtk::gio;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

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
        let notification = gio::Notification::new(title);
        notification.set_body(Some(&body));
        notification.set_priority(gio::NotificationPriority::Normal);
        self.application
            .send_notification(Some(&format!("job-{}", result.id)), &notification);
    }
}
/// Resolves the absolute path to the executable to use for desktop integrations.
/// Prefers the `APPIMAGE` environment variable when present and non-empty.
/// Otherwise, falls back to `std::env::current_exe()`.
pub fn resolve_launcher_executable() -> Result<PathBuf, String> {
    resolve_launcher_executable_from_env(std::env::var_os("APPIMAGE"), std::env::current_exe)
}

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
            '$' => escaped.push_str(r#"\$"#),
            '`' => escaped.push_str(r#"\`"#),
            other => escaped.push(other),
        }
    }
    escaped.push('"');

    Ok(escaped)
}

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

/// Installs native desktop file manager integration into the given HOME directory,
/// targeting the provided executable path.
pub fn install_desktop_service_menus_to(
    home_path: &Path,
    exe_path: &Path,
) -> Result<PathBuf, String> {
    let desktop_exec = escape_desktop_entry_exec_path(exe_path)?;
    let nautilus_exec = escape_shell_arg(exe_path)?;

    // 1. KDE Dolphin ServiceMenu
    let kio_dir = home_path.join(".local/share/kio/servicemenus");
    std::fs::create_dir_all(&kio_dir)
        .map_err(|e| format!("Failed to create KIO directory: {e}"))?;
    let kio_file = kio_dir.join("entropy.desktop");

    let kio_template = include_str!("../../../packaging/kio-servicemenus/entropy.desktop");
    let kio_content = generate_desktop_service_menu_content(kio_template, &desktop_exec)?;

    std::fs::write(&kio_file, &kio_content)
        .map_err(|e| format!("Failed to write KIO ServiceMenu: {e}"))?;

    // Also support KF5 legacy directory if kservices5 exists
    let kf5_dir = home_path.join(".local/share/kservices5/ServiceMenus");
    if let Ok(()) = std::fs::create_dir_all(&kf5_dir) {
        let _ = std::fs::write(kf5_dir.join("entropy.desktop"), &kio_content);
    }

    // Attempt to notify KDE sycoca cache if available
    for sycoca in &["kbuildsycoca5", "kbuildsycoca6"] {
        let _ = std::process::Command::new(sycoca)
            .arg("--noincremental")
            .status();
    }

    // 2. GNOME Nautilus Script
    let nautilus_dir = home_path.join(".local/share/nautilus/scripts");
    if std::fs::create_dir_all(&nautilus_dir).is_ok() {
        let nautilus_file = nautilus_dir.join("Entropy Radial Wheel");
        let nautilus_template = include_str!("../../../packaging/nautilus-scripts/Entropy");
        let nautilus_content = generate_nautilus_script_content(nautilus_template, &nautilus_exec)?;

        if std::fs::write(&nautilus_file, &nautilus_content).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &nautilus_file,
                    std::fs::Permissions::from_mode(0o755),
                );
            }
        }
    }

    Ok(kio_file)
}

/// Install native desktop file manager integration (Dolphin ServiceMenu and Nautilus Script).
pub fn install_desktop_service_menus() -> Result<PathBuf, String> {
    let home =
        std::env::var("HOME").map_err(|e| format!("HOME environment variable missing: {e}"))?;
    let exe_path = resolve_launcher_executable()?;
    install_desktop_service_menus_to(Path::new(&home), &exe_path)
}

const AUTOSTART_FILE_NAME: &str = "io.entropy.Entropy.desktop";

pub fn autostart_is_enabled_at(home: &Path) -> bool {
    home.join(".config/autostart")
        .join(AUTOSTART_FILE_NAME)
        .is_file()
}

pub fn autostart_is_enabled() -> bool {
    std::env::var_os("HOME").is_some_and(|home| autostart_is_enabled_at(Path::new(&home)))
}

pub fn set_autostart_enabled_at(
    home: &Path,
    executable: &Path,
    enabled: bool,
) -> Result<(), String> {
    let directory = home.join(".config/autostart");
    let destination = directory.join(AUTOSTART_FILE_NAME);
    if !enabled {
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
         X-GNOME-Autostart-enabled=true\n"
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

pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    let home = std::env::var("HOME")
        .map_err(|error| format!("HOME environment variable missing: {error}"))?;
    let executable = resolve_launcher_executable()?;
    set_autostart_enabled_at(Path::new(&home), &executable, enabled)
}

pub fn is_wayland_session() -> bool {
    crate::desktop_trigger::x11::detect_session_type()
        == crate::desktop_trigger::x11::DesktopSessionType::Wayland
}

#[cfg(test)]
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
        let path = Path::new("/path with \"quotes\" and \\backslash\\ and %percent%/entropy");
        let esc = escape_desktop_entry_exec_path(path).expect("should escape");
        assert_eq!(
            esc,
            "\"/path with \\\\\"quotes\\\\\" and \\\\\\\\backslash\\\\\\\\ and %%percent%%/entropy\""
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
        assert!(content.contains("X-KDE-Submenu=Entropy (Native Action Fallback)"));
        assert!(content.contains("[Desktop Action ConversionWheel]"));
        assert!(content.contains("Name=Convert (Native Action Fallback)"));
        assert!(content.contains("[Desktop Action ToolsWheel]"));
        assert!(content.contains("Name=Processing Tools (Native Action Fallback)"));
        assert!(content.contains("[Desktop Action ActionsWheel]"));
        assert!(content.contains("Name=File Actions (Native Action Fallback)"));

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
    }

    #[test]
    fn autostart_enable_and_disable_are_truthful_and_idempotent() {
        let directory = tempdir().expect("tempdir");
        let executable = Path::new("/opt/Entropy App/entropy");
        set_autostart_enabled_at(directory.path(), executable, true).expect("enable");
        assert!(autostart_is_enabled_at(directory.path()));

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

        set_autostart_enabled_at(directory.path(), executable, false).expect("disable");
        assert!(!autostart_is_enabled_at(directory.path()));
        set_autostart_enabled_at(directory.path(), executable, false).expect("disable again");
    }
}
