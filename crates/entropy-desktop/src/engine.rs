// SPDX-License-Identifier: AGPL-3.0-or-later
//! Private engine bundle location.
//!
//! Engines are resolved only inside the installation root. `PATH` is never
//! searched and no shell is invoked.

use std::path::PathBuf;

/// Resolve the directory that contains `share/entropy/engine-manifest.json`.
///
/// Honours `ENTROPY_INSTALL_ROOT` first, then the AppImage mount and the
/// executable's own directory/prefix, then the distro location.
pub fn install_root() -> Result<PathBuf, String> {
    if let Some(configured) = std::env::var_os("ENTROPY_INSTALL_ROOT") {
        let root = PathBuf::from(configured);
        if !root.is_absolute() {
            return Err("ENTROPY_INSTALL_ROOT must be an absolute path".to_string());
        }
        return Ok(root);
    }

    let mut candidates = Vec::new();
    if let Some(appdir) = std::env::var_os("APPDIR") {
        candidates.push(PathBuf::from(appdir).join("usr"));
    }
    if let Ok(executable) = std::env::current_exe()
        && let Some(directory) = executable.parent()
    {
        candidates.push(directory.to_path_buf());
        if let Some(prefix) = directory.parent() {
            candidates.push(prefix.to_path_buf());
        }
    }
    #[cfg(unix)]
    candidates.push(PathBuf::from("/usr/lib/entropy"));

    candidates
        .into_iter()
        .find(|candidate| {
            candidate
                .join("share/entropy/engine-manifest.json")
                .is_file()
        })
        .ok_or_else(|| "verified engine manifest was not found beside the application".to_string())
}
