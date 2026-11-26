// SPDX-License-Identifier: AGPL-3.0-or-later
//! Frontend-independent command-line launch contract.

use std::ffi::OsStr;
use std::path::PathBuf;

use entropy_core::capabilities::WheelCategory;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchCommand {
    Daemon,
    Settings,
    Onboarding,
    Standard {
        paths: Vec<PathBuf>,
    },
    Overlay {
        category: WheelCategory,
        paths: Vec<PathBuf>,
    },
    InstallServiceMenus,
}

fn parse_wheel_category(s: &str) -> Result<WheelCategory, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "conversion" => Ok(WheelCategory::Conversion),
        "tools" | "processing" => Ok(WheelCategory::ProcessingTools),
        "actions" | "fileactions" => Ok(WheelCategory::FileActions),
        other => Err(format!(
            "invalid wheel category '{other}': expected conversion, tools, or actions"
        )),
    }
}

pub fn parse_launch_command<S: AsRef<OsStr>>(args: &[S]) -> Result<LaunchCommand, String> {
    let mut is_daemon = false;
    let mut is_overlay = false;
    let mut show_settings = false;
    let mut show_onboarding = false;
    let mut category: Option<WheelCategory> = None;
    let mut install_menus = false;
    let mut paths = Vec::new();
    let mut after_dash_dash = false;

    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        let arg = arg.as_ref();
        if after_dash_dash {
            paths.push(PathBuf::from(arg));
        } else if arg == "--" {
            after_dash_dash = true;
        } else if arg == "--daemon" {
            is_daemon = true;
        } else if arg == "--settings" {
            show_settings = true;
        } else if arg == "--overlay" {
            is_overlay = true;
        } else if arg == "--onboarding" {
            show_onboarding = true;
        } else if arg == "--install-service-menus" {
            install_menus = true;
        } else if arg == "--wheel" {
            is_overlay = true;
            let cat_str = iter.next().ok_or_else(|| {
                "missing argument for --wheel: expected conversion, tools, or actions".to_string()
            })?;
            category = Some(parse_wheel_category(
                cat_str
                    .as_ref()
                    .to_str()
                    .ok_or_else(|| "wheel category must be UTF-8".to_string())?,
            )?);
        } else if let Some(cat_str) = arg.to_str().and_then(|arg| arg.strip_prefix("--wheel=")) {
            is_overlay = true;
            category = Some(parse_wheel_category(cat_str)?);
        } else if !arg.as_encoded_bytes().starts_with(b"-") {
            paths.push(PathBuf::from(arg));
        } else {
            return Err(format!("unknown option '{}'", arg.to_string_lossy()));
        }
    }

    if is_daemon {
        if is_overlay || show_settings || show_onboarding || install_menus || !paths.is_empty() {
            return Err("cannot combine --daemon with other options or paths".to_string());
        }
        Ok(LaunchCommand::Daemon)
    } else if show_settings {
        if is_overlay || show_onboarding || install_menus || !paths.is_empty() {
            return Err("cannot combine --settings with other options or paths".to_string());
        }
        Ok(LaunchCommand::Settings)
    } else if show_onboarding {
        if is_overlay || install_menus || !paths.is_empty() {
            return Err("cannot combine --onboarding with other options or paths".to_string());
        }
        Ok(LaunchCommand::Onboarding)
    } else if install_menus {
        Ok(LaunchCommand::InstallServiceMenus)
    } else if is_overlay {
        if paths.is_empty() {
            return Err("overlay mode requires at least one file path".to_string());
        }
        Ok(LaunchCommand::Overlay {
            category: category.unwrap_or(WheelCategory::Conversion),
            paths,
        })
    } else {
        Ok(LaunchCommand::Standard { paths })
    }
}

/// Overlay request accumulated from one or more Explorer per-item launches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOverlay {
    pub category: WheelCategory,
    pub paths: Vec<PathBuf>,
}

/// Pure merge buffer: same-category requests are unioned (deduplicated, order
/// preserved, bounded by `MAX_DROPPED_PATHS`); a different category flushes
/// the buffered request so it is never mixed with the new one.
#[derive(Debug, Default)]
pub struct OverlayCoalescer {
    pending: Option<PendingOverlay>,
}

impl OverlayCoalescer {
    /// Buffer `paths`; returns the previously buffered request when its
    /// category differs from `category`.
    pub fn push(&mut self, category: WheelCategory, paths: Vec<PathBuf>) -> Option<PendingOverlay> {
        use crate::desktop_trigger::paths::MAX_DROPPED_PATHS;

        let flushed = match &self.pending {
            Some(pending) if pending.category != category => self.pending.take(),
            _ => None,
        };
        let pending = self.pending.get_or_insert_with(|| PendingOverlay {
            category,
            paths: Vec::new(),
        });
        for path in paths {
            if pending.paths.len() >= MAX_DROPPED_PATHS {
                break;
            }
            if !pending.paths.contains(&path) {
                pending.paths.push(path);
            }
        }
        flushed
    }

    pub fn take(&mut self) -> Option<PendingOverlay> {
        self.pending.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_launch_command() {
        let cmd = parse_launch_command(&["entropy".to_string()]);
        assert_eq!(cmd, Ok(LaunchCommand::Standard { paths: vec![] }));

        let cmd2 = parse_launch_command(&[
            "entropy".to_string(),
            "/path/to/1.png".to_string(),
            "/path/to/2.pdf".to_string(),
        ]);
        assert_eq!(
            cmd2,
            Ok(LaunchCommand::Standard {
                paths: vec![
                    PathBuf::from("/path/to/1.png"),
                    PathBuf::from("/path/to/2.pdf")
                ]
            })
        );

        let cmd3 = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel".to_string(),
            "tools".to_string(),
            "/path/to/3.jpg".to_string(),
        ]);
        assert_eq!(
            cmd3,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::ProcessingTools,
                paths: vec![PathBuf::from("/path/to/3.jpg")]
            })
        );

        let cmd4 = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel=actions".to_string(),
            "/path/to/4.txt".to_string(),
        ]);
        assert_eq!(
            cmd4,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::FileActions,
                paths: vec![PathBuf::from("/path/to/4.txt")]
            })
        );

        let cmd5 =
            parse_launch_command(&["entropy".to_string(), "--install-service-menus".to_string()]);
        assert_eq!(cmd5, Ok(LaunchCommand::InstallServiceMenus));

        let cmd6 = parse_launch_command(&["entropy".to_string(), "--settings".to_string()]);
        assert_eq!(cmd6, Ok(LaunchCommand::Settings));
    }

    #[test]
    fn test_parse_launch_command_overlay_with_dash_dash() {
        let cmd = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel".to_string(),
            "conversion".to_string(),
            "--".to_string(),
            "/path/to/doc.pdf".to_string(),
        ]);
        assert_eq!(
            cmd,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::Conversion,
                paths: vec![PathBuf::from("/path/to/doc.pdf")]
            })
        );

        let cmd2 = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel".to_string(),
            "tools".to_string(),
            "--".to_string(),
            "/path/to/video.mp4".to_string(),
        ]);
        assert_eq!(
            cmd2,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::ProcessingTools,
                paths: vec![PathBuf::from("/path/to/video.mp4")]
            })
        );

        let cmd3 = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel".to_string(),
            "actions".to_string(),
            "--".to_string(),
            "/path/to/archive.zip".to_string(),
        ]);
        assert_eq!(
            cmd3,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::FileActions,
                paths: vec![PathBuf::from("/path/to/archive.zip")]
            })
        );
    }

    #[test]
    fn test_parse_launch_command_rejections() {
        // Empty paths with --overlay
        assert!(parse_launch_command(&["entropy".to_string(), "--overlay".to_string()]).is_err());
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel".to_string(),
                "conversion".to_string(),
            ])
            .is_err()
        );
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel".to_string(),
                "tools".to_string(),
                "--".to_string(),
            ])
            .is_err()
        );

        // Invalid wheel category
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel".to_string(),
                "bogus".to_string(),
                "/path/to/file.png".to_string(),
            ])
            .is_err()
        );
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel=invalid".to_string(),
                "/path/to/file.png".to_string(),
            ])
            .is_err()
        );

        // Missing argument for --wheel
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel".to_string(),
            ])
            .is_err()
        );
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--settings".to_string(),
                "/path/to/file.png".to_string(),
            ])
            .is_err()
        );
    }
}
