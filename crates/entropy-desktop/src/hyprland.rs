// SPDX-License-Identifier: AGPL-3.0-or-later
//! Hyprland integration that the compositor offers no standard hook for.
//!
//! Hyprland neither runs XDG autostart entries nor reaches
//! `graphical-session.target` unless started through a session manager, so
//! Entropy keeps one managed block in the user's Hyprland config. In a Lua
//! config the block disables open/close animations on Entropy's layer surfaces
//! (a sliding drop target reports drag coordinates relative to its moving
//! position); in either syntax it starts the daemon when Launch at login is on.
//! Older hyprlang configs get only `exec-once`, the one directive whose syntax
//! is stable across those releases. Everything outside the block is left
//! byte-for-byte unchanged.

use std::path::{Path, PathBuf};

const BEGIN: &str = "BEGIN Entropy (managed by Entropy; edit Launch at login in Entropy settings)";
const END: &str = "END Entropy";

/// Which syntax the user's main Hyprland config uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Syntax {
    Lua,
    Hyprlang,
}

impl Syntax {
    fn comment(self) -> &'static str {
        match self {
            Self::Lua => "--",
            Self::Hyprlang => "#",
        }
    }
}

/// Main config Hyprland loads from `dir`: `hyprland.lua` takes precedence.
fn main_config(dir: &Path) -> Option<(PathBuf, Syntax)> {
    [
        ("hyprland.lua", Syntax::Lua),
        ("hyprland.conf", Syntax::Hyprlang),
    ]
    .into_iter()
    .map(|(name, syntax)| (dir.join(name), syntax))
    .find(|(path, _)| path.is_file())
}

/// Only plain absolute paths are written into compositor config, so no quoting
/// rules of Lua, hyprlang or the shell behind `exec` can be hit.
fn checked_executable(executable: &Path) -> Result<&str, String> {
    let text = executable
        .to_str()
        .filter(|_| executable.is_absolute())
        .filter(|text| {
            text.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b))
        })
        .ok_or_else(|| {
            format!(
                "launcher path is not safe for Hyprland config: {}",
                executable.display()
            )
        })?;
    Ok(text)
}

/// The managed block, or `None` when it has nothing to say and is removed.
fn block(syntax: Syntax, executable: Option<&str>) -> Option<String> {
    let body = match syntax {
        Syntax::Lua => {
            let mut body = String::from(
                "hl.layer_rule({ match = { namespace = \"^entropy-.*$\" }, no_anim = true })\n",
            );
            if let Some(exe) = executable {
                body.push_str(&format!(
                    "hl.on(\"hyprland.start\", function()\n    hl.exec_cmd(\"{exe} --daemon\")\nend)\n"
                ));
            }
            body
        }
        Syntax::Hyprlang => format!("exec-once = {} --daemon\n", executable?),
    };
    let c = syntax.comment();
    Some(format!("{c} {BEGIN}\n{body}{c} {END}\n"))
}

/// Replace, append or remove the managed block in `text`. `None` if `text`
/// holds a damaged block (a begin marker without its end), which is never
/// rewritten.
fn with_block(text: &str, syntax: Syntax, block: Option<&str>) -> Option<String> {
    let c = syntax.comment();
    let begin = format!("{c} {BEGIN}\n");
    let end = format!("{c} {END}\n");
    let block = block.unwrap_or_default();
    match text.find(&begin) {
        Some(start) => {
            let stop = text[start..].find(&end)? + start + end.len();
            Some(format!("{}{block}{}", &text[..start], &text[stop..]))
        }
        None if block.is_empty() => Some(text.to_owned()),
        None if text.is_empty() || text.ends_with('\n') => Some(format!("{text}\n{block}")),
        None => Some(format!("{text}\n\n{block}")),
    }
}

/// Bring the managed block in the Hyprland config under `dir` up to date.
/// Returns whether the file changed. No config, no change: Entropy never
/// creates a Hyprland config for a user who does not have one.
pub fn sync_at(dir: &Path, executable: &Path, autostart: bool) -> Result<bool, String> {
    let Some((path, syntax)) = main_config(dir) else {
        return Ok(false);
    };
    let exe = autostart
        .then(|| checked_executable(executable))
        .transpose()?;
    // Dotfile setups symlink the config: write the file it points to.
    let path = std::fs::canonicalize(&path)
        .map_err(|error| format!("resolve {}: {error}", path.display()))?;
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    let updated = with_block(&text, syntax, block(syntax, exe).as_deref()).ok_or_else(|| {
        format!(
            "{} has an unterminated Entropy block; leaving it unchanged",
            path.display()
        )
    })?;
    if updated == text {
        return Ok(false);
    }
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(&path)
        .map_err(|error| format!("stat {}: {error}", path.display()))?
        .permissions()
        .mode()
        & 0o7777;
    crate::platform::publish_executable_file(&path, &updated, mode)?;
    Ok(true)
}

/// [`sync_at`] for the current user's `$XDG_CONFIG_HOME/hypr` (or `~/.config/hypr`).
pub fn sync(autostart: bool) -> Result<bool, String> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".config")))
        .ok_or("HOME environment variable missing")?;
    let executable = crate::platform::resolve_launcher_executable()?;
    sync_at(&config_home.join("hypr"), &executable, autostart)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/opt/entropy-tauri/bin/entropy";

    fn dir_with(name: &str, text: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(name), text).unwrap();
        dir
    }

    #[test]
    fn lua_block_is_appended_once_and_user_text_kept() {
        let user = "hl.on(\"hyprland.start\", function()\n    hl.exec_cmd(\"waybar\")\nend)\n";
        let dir = dir_with("hyprland.lua", user);
        assert!(sync_at(dir.path(), Path::new(EXE), true).unwrap());
        let text = std::fs::read_to_string(dir.path().join("hyprland.lua")).unwrap();
        assert!(text.starts_with(user));
        assert!(text.contains("no_anim = true"));
        assert!(text.contains(&format!("hl.exec_cmd(\"{EXE} --daemon\")")));
        assert!(!sync_at(dir.path(), Path::new(EXE), true).unwrap());
        assert_eq!(text.matches(BEGIN).count(), 1);
    }

    #[test]
    fn disabling_autostart_keeps_lua_rule_and_drops_daemon_line() {
        let dir = dir_with("hyprland.lua", "hl.env(\"A\", \"1\")");
        sync_at(dir.path(), Path::new(EXE), true).unwrap();
        assert!(sync_at(dir.path(), Path::new(EXE), false).unwrap());
        let text = std::fs::read_to_string(dir.path().join("hyprland.lua")).unwrap();
        assert!(text.starts_with("hl.env(\"A\", \"1\")\n"));
        assert!(text.contains("no_anim = true"));
        assert!(!text.contains("--daemon"));
    }

    #[test]
    fn hyprlang_gets_exec_once_only_while_autostart_is_on() {
        let user = "monitor = , preferred, auto, 1\n";
        let dir = dir_with("hyprland.conf", user);
        assert!(!sync_at(dir.path(), Path::new(EXE), false).unwrap());
        assert!(sync_at(dir.path(), Path::new(EXE), true).unwrap());
        let text = std::fs::read_to_string(dir.path().join("hyprland.conf")).unwrap();
        assert!(text.contains(&format!("\nexec-once = {EXE} --daemon\n")));
        assert!(!text.contains("layerrule"));
        assert!(sync_at(dir.path(), Path::new(EXE), false).unwrap());
        let text = std::fs::read_to_string(dir.path().join("hyprland.conf")).unwrap();
        assert!(text.starts_with(user) && !text.contains(BEGIN));
    }

    #[test]
    fn lua_config_wins_over_conf_and_no_config_is_never_created() {
        let empty = tempfile::tempdir().unwrap();
        assert!(!sync_at(empty.path(), Path::new(EXE), true).unwrap());
        assert_eq!(std::fs::read_dir(empty.path()).unwrap().count(), 0);

        let dir = dir_with("hyprland.lua", "");
        std::fs::write(dir.path().join("hyprland.conf"), "").unwrap();
        sync_at(dir.path(), Path::new(EXE), true).unwrap();
        assert!(
            std::fs::read_to_string(dir.path().join("hyprland.conf"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn symlinked_config_is_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles.lua");
        std::fs::write(&real, "").unwrap();
        let hypr = dir.path().join("hypr");
        std::fs::create_dir(&hypr).unwrap();
        std::os::unix::fs::symlink(&real, hypr.join("hyprland.lua")).unwrap();
        sync_at(&hypr, Path::new(EXE), true).unwrap();
        assert!(hypr.join("hyprland.lua").is_symlink());
        assert!(std::fs::read_to_string(&real).unwrap().contains(BEGIN));
    }

    #[test]
    fn unsafe_paths_and_damaged_blocks_are_refused_without_writing() {
        let dir = dir_with("hyprland.lua", "");
        assert!(
            sync_at(
                dir.path(),
                Path::new("/opt/a\"; rm -rf ~; \"/entropy"),
                true
            )
            .is_err()
        );
        assert!(
            std::fs::read_to_string(dir.path().join("hyprland.lua"))
                .unwrap()
                .is_empty()
        );

        let damaged = format!("-- {BEGIN}\nhl.exec_cmd(\"x\")\n");
        let dir = dir_with("hyprland.lua", &damaged);
        assert!(sync_at(dir.path(), Path::new(EXE), true).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("hyprland.lua")).unwrap(),
            damaged
        );
    }
}
