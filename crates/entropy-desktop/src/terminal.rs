// SPDX-License-Identifier: AGPL-3.0-or-later
//! Opens the user's terminal in the folders of a selection.
//!
//! This is a desktop action only; processing engines never resolve through
//! these paths. Terminals are found by absolute path (never via `PATH`), every
//! folder is passed as one raw argument (no shell, no templates), and the child
//! gets an explicit environment free of bundle loader/module overrides.
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const MAX_ITEMS: usize = 500;

fn validate(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() || paths.len() > MAX_ITEMS {
        return Err("Select between 1 and 500 local items".into());
    }
    crate::desktop_trigger::paths::validate_local_paths(paths).map_err(|e| e.to_string())?;
    Ok(())
}

/// Host desktop services must not inherit bundle loader/module overrides.
/// Keep only session identity and localization; children resolve desktop helpers
/// through the fixed host PATH, never a bundle directory or caller-controlled PATH.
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
    use std::os::unix::fs::PermissionsExt as _;
    path.is_absolute()
        && std::fs::metadata(path)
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
fn windows_terminal_arguments(executable: &Path, folder: &Path) -> Vec<OsString> {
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
fn unix_terminal_arguments(executable: &Path, folder: &Path) -> Vec<OsString> {
    match executable.file_name().and_then(|n| n.to_str()) {
        Some("konsole") => vec!["--workdir".into(), folder.as_os_str().to_owned()],
        Some("gnome-terminal" | "xfce4-terminal") => {
            vec!["--working-directory".into(), folder.as_os_str().to_owned()]
        }
        _ => Vec::new(),
    }
}

fn launch(executable: &Path, args: &[OsString], directory: &Path) -> Result<(), String> {
    let mut command = host_command(executable);
    command.args(args).current_dir(directory);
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

/// Distinct containing folders of the selection (the folder itself for directories).
fn folders(paths: &[PathBuf]) -> Result<BTreeSet<PathBuf>, String> {
    let mut folders = BTreeSet::new();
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
fn find_terminal() -> Result<&'static Path, String> {
    TERMINALS
        .iter()
        .map(|path| Path::new(*path))
        .find(|path| installed_executable(path))
        .ok_or_else(|| {
            "Install Konsole, GNOME Terminal, Xfce Terminal, or xterm to use Terminal".into()
        })
}

#[cfg(windows)]
fn find_terminal() -> Result<PathBuf, String> {
    windows_terminals()
        .into_iter()
        .find(|path| installed_executable(path))
        .ok_or_else(|| "Windows Terminal, PowerShell, or the command prompt was not found".into())
}

#[cfg(unix)]
fn arguments(executable: &Path, folder: &Path) -> Vec<OsString> {
    unix_terminal_arguments(executable, folder)
}

#[cfg(windows)]
fn arguments(executable: &Path, folder: &Path) -> Vec<OsString> {
    windows_terminal_arguments(executable, folder)
}

/// Whether a supported terminal is installed.
pub fn available() -> bool {
    #[cfg(unix)]
    {
        TERMINALS
            .iter()
            .any(|path| installed_executable(Path::new(path)))
    }
    #[cfg(windows)]
    {
        find_terminal().is_ok()
    }
}

/// Opens one terminal per distinct folder of `paths`, each in that folder.
pub fn open(paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    let executable = find_terminal()?;
    #[cfg(windows)]
    let executable = executable.as_path();
    for folder in folders(paths)? {
        launch(executable, &arguments(executable, &folder), &folder)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_terminal_arguments_open_the_folder_without_unsupported_switches() {
        let folder = Path::new("folder");
        assert_eq!(
            windows_terminal_arguments(Path::new("wt.exe"), folder),
            [OsString::from("-d"), OsString::from("folder")]
        );
        assert_eq!(
            windows_terminal_arguments(Path::new("PowerShell.exe"), folder),
            [OsString::from("-NoExit"), OsString::from("-NoProfile")]
        );
        assert!(windows_terminal_arguments(Path::new("cmd.exe"), folder).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn unix_terminals_receive_the_raw_folder_as_one_argument() {
        let folder = Path::new("/tmp/a folder; $(touch x)");
        for (terminal, flag) in [
            ("/usr/bin/konsole", "--workdir"),
            ("/usr/bin/gnome-terminal", "--working-directory"),
            ("/usr/bin/xfce4-terminal", "--working-directory"),
        ] {
            assert_eq!(
                unix_terminal_arguments(Path::new(terminal), folder),
                [OsString::from(flag), folder.as_os_str().to_owned()]
            );
        }
        assert!(unix_terminal_arguments(Path::new("/usr/bin/xterm"), folder).is_empty());
    }

    #[test]
    fn one_folder_per_distinct_directory_with_directories_opened_themselves() {
        let root = tempfile::tempdir().unwrap();
        let sub = root.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let a = root.path().join("a.txt");
        let b = root.path().join("b.txt");
        let inside = sub.join("c.txt");
        for file in [&a, &b, &inside] {
            std::fs::write(file, b"x").unwrap();
        }
        let found = folders(&[a, b, inside, sub.clone()]).unwrap();
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            [root.path().to_path_buf(), sub]
        );
    }

    #[test]
    fn selections_outside_the_supported_size_are_rejected() {
        assert!(open(&[]).is_err());
        let too_many = vec![PathBuf::from("/x"); MAX_ITEMS + 1];
        assert!(open(&too_many).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn executables_must_be_absolute_executable_regular_files() {
        use std::os::unix::fs::PermissionsExt as _;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("application");
        std::fs::write(&path, b"not executable").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!installed_executable(&path));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(installed_executable(&path));
        assert!(!installed_executable(directory.path()));
        assert!(!installed_executable(Path::new("xterm")));
    }

    #[cfg(unix)]
    #[test]
    fn desktop_child_environment_is_explicit_and_excludes_loader_overrides() {
        let command = host_command(Path::new("/usr/bin/xterm"));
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
}
