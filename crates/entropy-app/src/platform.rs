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
        let notification = gio::Notification::new(title);
        notification.set_body(Some(&body));
        notification.set_priority(gio::NotificationPriority::Normal);
        self.application
            .send_notification(Some(&format!("job-{}", result.id)), &notification);
    }
}
/// Resolves the stable launcher to use for desktop integrations.
/// AppDir launches use `$APPDIR/AppRun`, AppImages use `$APPIMAGE`, and
/// unbundled development builds fall back to `std::env::current_exe()`.
pub fn resolve_launcher_executable() -> Result<PathBuf, String> {
    if let Some(launcher) = resolve_appdir_launcher(std::env::var_os("APPDIR")) {
        return Ok(launcher);
    }
    resolve_launcher_executable_from_env(std::env::var_os("APPIMAGE"), std::env::current_exe)
}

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
            '$' => escaped.push_str(r#"\\$"#),
            '`' => escaped.push_str(r#"\\`"#),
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

/// Install native desktop file manager integration (Dolphin ServiceMenu and Nautilus Script).
pub fn install_desktop_service_menus() -> Result<PathBuf, String> {
    let home =
        std::env::var("HOME").map_err(|e| format!("HOME environment variable missing: {e}"))?;
    let exe_path = resolve_launcher_executable()?;
    install_desktop_service_menus_to(Path::new(&home), &exe_path)
}

const AUTOSTART_FILE_NAME: &str = "io.entropy.Entropy.desktop";

/// Autostart entry installed by the system package, if any.
const SYSTEM_AUTOSTART: &str = "/etc/xdg/autostart/io.entropy.Entropy.desktop";

pub fn autostart_is_enabled_at(home: &Path, system_autostart: &Path) -> bool {
    match std::fs::read_to_string(home.join(".config/autostart").join(AUTOSTART_FILE_NAME)) {
        Ok(user) => !user.lines().any(|l| l.trim() == "Hidden=true"),
        Err(_) => system_autostart.is_file(),
    }
}

pub fn autostart_is_enabled() -> bool {
    std::env::var_os("HOME")
        .is_some_and(|home| autostart_is_enabled_at(Path::new(&home), Path::new(SYSTEM_AUTOSTART)))
}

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
