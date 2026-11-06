// SPDX-License-Identifier: AGPL-3.0-or-later
//! Persistent local TOML configuration for Entropy.
//!
//! [`Settings`] captures every user-visible preference. [`ConfigStore`] owns
//! atomic read/write against a single TOML file with parent-directory creation,
//! same-directory temporary write, `fsync`, atomic rename, and restrictive Unix
//! permissions.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

// ---------------------------------------------------------------------------
// Domain enums
// ---------------------------------------------------------------------------

/// Appearance mode selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

/// Wheel activation style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WheelMode {
    /// Press-hold to open, release to commit.
    Hold,
    /// Click or shortcut to toggle; click/Enter commits.
    Toggle,
}

/// What to do when an output file already exists at the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollisionPolicy {
    /// Append a numeric suffix: `photo (1).jpg`.
    Rename,
    /// Prompt the user before proceeding.
    Ask,
    /// Skip files that would collide.
    Skip,
}

/// Compression effort preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompressionPreset {
    Fast,
    Balanced,
    Max,
}

// ---------------------------------------------------------------------------
// Color helpers
// ---------------------------------------------------------------------------

/// An sRGB hex colour validated at parse time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexColor {
    /// Red channel 0–255.
    pub r: u8,
    /// Green channel 0–255.
    pub g: u8,
    /// Blue channel 0–255.
    pub b: u8,
}

impl HexColor {
    /// Parse a `#RRGGBB` hex string. Returns `None` on any other format.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.strip_prefix('#')?;
        if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }

    /// Relative luminance per WCAG 2.x (sRGB linear).
    pub fn relative_luminance(&self) -> f64 {
        fn linearise(c: u8) -> f64 {
            let s = f64::from(c) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linearise(self.r) + 0.7152 * linearise(self.g) + 0.0722 * linearise(self.b)
    }

    /// WCAG 2.x contrast ratio between two colours, always ≥ 1.
    pub fn contrast_ratio(&self, other: &Self) -> f64 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (lighter, darker) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (lighter + 0.05) / (darker + 0.05)
    }

    fn to_hex_string(&self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

impl fmt::Display for HexColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex_string())
    }
}

impl Serialize for HexColor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex_string())
    }
}

impl<'de> Deserialize<'de> for HexColor {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("invalid hex color: {s}")))
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// Complete application configuration.
///
/// Every field has a meaningful default that satisfies accessibility constraints
/// out of the box.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    // -- Appearance --
    pub theme: ThemeMode,
    pub accent_color: HexColor,
    pub text_color: HexColor,

    // -- Wheel --
    pub wheel_mode: WheelMode,

    // -- Shortcuts --
    /// Maps logical action names to GTK accelerator strings (e.g. `"<Ctrl>o"`).
    pub shortcuts: HashMap<String, String>,

    // -- Output --
    /// Default output directory. Empty means "beside input".
    pub output_directory: String,
    /// Naming template for outputs. Must be non-empty and contain `{name}`.
    pub naming_template: String,
    pub collision_policy: CollisionPolicy,

    // -- Processing --
    pub compression_preset: CompressionPreset,
    /// Maximum parallel jobs (1–64).
    pub concurrency: u32,
    /// Whether to animate wheel transitions.
    pub animations_enabled: bool,

    // -- History & notifications --
    pub history_enabled: bool,
    /// Maximum number of history entries to retain (1–100_000).
    pub history_limit: u32,
    pub notifications_enabled: bool,
}

/// Royal-blue accessible defaults.
impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            // Royal-blue accent from the design tokens (light value).
            accent_color: HexColor {
                r: 0x31,
                g: 0x57,
                b: 0xD5,
            },
            // Near-black text on light surfaces.
            text_color: HexColor {
                r: 0x17,
                g: 0x1A,
                b: 0x23,
            },
            wheel_mode: WheelMode::Hold,
            shortcuts: default_shortcuts(),
            output_directory: String::new(),
            naming_template: "{name}".to_owned(),
            collision_policy: CollisionPolicy::Rename,
            compression_preset: CompressionPreset::Balanced,
            concurrency: 4,
            animations_enabled: true,
            history_enabled: true,
            history_limit: 1000,
            notifications_enabled: true,
        }
    }
}

fn default_shortcuts() -> HashMap<String, String> {
    let mut m = HashMap::new();
    m.insert("open_files".into(), "<Ctrl>o".into());
    m.insert("settings".into(), "<Ctrl>comma".into());
    m.insert("quit".into(), "<Ctrl>q".into());
    m.insert("wheel_toggle".into(), "space".into());
    m.insert("history".into(), "<Ctrl>h".into());
    m
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Minimum WCAG AA contrast ratio for normal text.
const MIN_CONTRAST_NORMAL: f64 = 4.5;

/// Minimum WCAG AA contrast ratio for large text and UI components.
const MIN_CONTRAST_LARGE: f64 = 3.0;

/// Light theme background surface hex.
pub const LIGHT_SURFACE_HEX: &str = "#F7F8FC";

/// Dark theme background surface hex.
pub const DARK_SURFACE_HEX: &str = "#17191F";

/// A single validation failure.
#[derive(Debug, Clone, PartialEq)]
pub enum ValidationError {
    /// Accent/text contrast ratio is below WCAG AA for normal text.
    InsufficientContrast { ratio: f64, minimum: f64 },
    /// Contrast ratio for a color against the theme surface is insufficient.
    InsufficientSurfaceContrast {
        target: String,
        ratio: f64,
        minimum: f64,
    },
    DuplicateShortcut {
        accelerator: String,
        action_a: String,
        action_b: String,
    },
    /// Concurrency is out of the allowed 1–64 range.
    ConcurrencyOutOfRange { value: u32 },
    /// History limit is out of the allowed 1–100 000 range.
    HistoryLimitOutOfRange { value: u32 },
    /// Naming template is empty or missing `{name}`.
    InvalidNamingTemplate { template: String },
    /// A color string could not be parsed as `#RRGGBB`.
    InvalidColor { field: String, value: String },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsufficientContrast { ratio, minimum } => {
                write!(
                    f,
                    "contrast ratio {ratio:.2}:1 is below required {minimum:.1}:1"
                )
            }
            Self::InsufficientSurfaceContrast {
                target,
                ratio,
                minimum,
            } => {
                write!(
                    f,
                    "{target} contrast ratio {ratio:.2}:1 is below required {minimum:.1}:1"
                )
            }
            Self::DuplicateShortcut {
                accelerator,
                action_a,
                action_b,
            } => {
                write!(
                    f,
                    "shortcut \"{accelerator}\" is bound to both \"{action_a}\" and \"{action_b}\""
                )
            }
            Self::ConcurrencyOutOfRange { value } => {
                write!(f, "concurrency {value} is outside 1–64")
            }
            Self::HistoryLimitOutOfRange { value } => {
                write!(f, "history_limit {value} is outside 1–100000")
            }
            Self::InvalidNamingTemplate { template } => {
                write!(
                    f,
                    "naming template {template:?} must be non-empty and contain {{name}}"
                )
            }
            Self::InvalidColor { field, value } => {
                write!(
                    f,
                    "{field} color {value:?} is not a valid #RRGGBB hex string"
                )
            }
        }
    }
}

impl Settings {
    /// Validate all constraints. Returns the full list of violations so the
    /// settings UI can highlight every problem at once.
    pub fn validate(&self) -> Vec<ValidationError> {
        let mut errs = Vec::new();

        // -- Contrast --
        let surface_hex = match self.theme {
            ThemeMode::Light => Some(LIGHT_SURFACE_HEX),
            ThemeMode::Dark => Some(DARK_SURFACE_HEX),
            ThemeMode::System => None,
        };
        if let Some(surf_hex) = surface_hex
            && let Some(surface) = HexColor::parse(surf_hex)
        {
            let accent_ratio = self.accent_color.contrast_ratio(&surface);
            if accent_ratio < MIN_CONTRAST_LARGE {
                errs.push(ValidationError::InsufficientSurfaceContrast {
                    target: "accent".to_owned(),
                    ratio: accent_ratio,
                    minimum: MIN_CONTRAST_LARGE,
                });
            }
            let text_ratio = self.text_color.contrast_ratio(&surface);
            if text_ratio < MIN_CONTRAST_NORMAL {
                errs.push(ValidationError::InsufficientSurfaceContrast {
                    target: "text".to_owned(),
                    ratio: text_ratio,
                    minimum: MIN_CONTRAST_NORMAL,
                });
            }
        }
        // -- Duplicate shortcuts --
        // Build accelerator → action map, report first collision per key.
        let mut accel_to_action: HashMap<&str, &str> = HashMap::new();
        for (action, accel) in &self.shortcuts {
            if let Some(&prev_action) = accel_to_action.get(accel.as_str()) {
                errs.push(ValidationError::DuplicateShortcut {
                    accelerator: accel.clone(),
                    action_a: prev_action.to_owned(),
                    action_b: action.clone(),
                });
            } else {
                accel_to_action.insert(accel.as_str(), action.as_str());
            }
        }

        // -- Concurrency --
        if self.concurrency < 1 || self.concurrency > 64 {
            errs.push(ValidationError::ConcurrencyOutOfRange {
                value: self.concurrency,
            });
        }

        // -- History limit --
        if self.history_limit < 1 || self.history_limit > 100_000 {
            errs.push(ValidationError::HistoryLimitOutOfRange {
                value: self.history_limit,
            });
        }

        // -- Naming template --
        if self.naming_template.is_empty() || !self.naming_template.contains("{name}") {
            errs.push(ValidationError::InvalidNamingTemplate {
                template: self.naming_template.clone(),
            });
        }

        errs
    }
}

// ---------------------------------------------------------------------------
// Config errors
// ---------------------------------------------------------------------------

/// Errors raised by [`ConfigStore`] operations.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("IO error: {0}")]
    Io(#[from] io::Error),

    #[error("TOML parse error: {0}")]
    Parse(#[from] toml::de::Error),

    #[error("TOML serialization error: {0}")]
    Serialize(#[from] toml::ser::Error),

    #[error("settings validation failed: {errors:?}")]
    Validation { errors: Vec<ValidationError> },
}

// ---------------------------------------------------------------------------
// ConfigStore
// ---------------------------------------------------------------------------

/// Atomic TOML configuration backed by a single file.
///
/// # File safety
///
/// * Missing file → returns [`Settings::default()`].
/// * Malformed TOML → returns [`ConfigError::Parse`] without touching the file.
/// * Writes go through a temporary file in the same directory, `fsync`, then
///   atomic rename. On Unix the file is created with mode `0o600`.
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    /// Create a store targeting the given path. The file need not exist yet.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Create a store at the platform-conventional location.
    ///
    /// Uses `$XDG_CONFIG_HOME/entropy/settings.toml` via the `directories`
    /// crate, falling back to `~/.config/entropy/settings.toml`.
    pub fn default_location() -> Self {
        let dir = directories::ProjectDirs::from("", "", "entropy")
            .map(|p| p.config_dir().to_owned())
            .unwrap_or_else(|| {
                let mut p = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
                p.push(".config");
                p.push("entropy");
                p
            });
        Self::at(dir.join("settings.toml"))
    }

    /// Path that this store reads and writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load settings from disk. Returns defaults on missing file, typed parse
    /// errors on malformed TOML. Does **not** validate; call
    /// [`Settings::validate`] separately.
    pub fn load(&self) -> Result<Settings, ConfigError> {
        match std::fs::read_to_string(&self.path) {
            Ok(contents) => {
                let settings: Settings = toml::from_str(&contents)?;
                Ok(settings)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(ConfigError::Io(e)),
        }
    }

    /// Validate and persist settings atomically.
    ///
    /// 1. Validates all constraints; returns `ConfigError::Validation` on
    ///    failure without writing anything.
    /// 2. Creates parent directories if missing.
    /// 3. Writes to a temporary file in the same directory.
    /// 4. Calls `fsync` on the file descriptor (Unix).
    /// 5. Renames the temporary file over the target path.
    /// 6. On Unix, sets file permissions to `0o600`.
    pub fn save(&self, settings: &Settings) -> Result<(), ConfigError> {
        let errors = settings.validate();
        if !errors.is_empty() {
            return Err(ConfigError::Validation { errors });
        }

        let serialized = toml::to_string_pretty(settings)?;

        // Ensure parent directory exists.
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Write to a temporary file in the same directory so rename is
        // guaranteed to be same-filesystem.
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        let tmp_path = parent.join(format!(".settings.{}.tmp", std::process::id()));

        std::fs::write(&tmp_path, serialized.as_bytes())?;

        // Sync contents to disk before rename.
        sync_and_restrict(&tmp_path)?;

        // Atomic rename.
        std::fs::rename(&tmp_path, &self.path)?;

        Ok(())
    }
}

/// Fsync the file and set restrictive permissions on Unix.
fn sync_and_restrict(path: &Path) -> Result<(), io::Error> {
    // Open for reading to call fsync.
    let file = std::fs::File::open(path)?;
    file.sync_all()?;

    // Restrictive permissions on Unix: owner read/write only.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- HexColor --

    #[test]
    fn hex_parse_valid() {
        let c = HexColor::parse("#3157D5").unwrap();
        assert_eq!(c.r, 0x31);
        assert_eq!(c.g, 0x57);
        assert_eq!(c.b, 0xD5);
    }

    #[test]
    fn hex_parse_lowercase() {
        let c = HexColor::parse("#aabbcc").unwrap();
        assert_eq!(c.r, 0xAA);
        assert_eq!(c.g, 0xBB);
        assert_eq!(c.b, 0xCC);
    }

    #[test]
    fn hex_parse_rejects_short() {
        assert!(HexColor::parse("#FFF").is_none());
    }

    #[test]
    fn hex_parse_rejects_no_hash() {
        assert!(HexColor::parse("3157D5").is_none());
    }

    #[test]
    fn hex_parse_rejects_invalid_chars() {
        assert!(HexColor::parse("#GGHHII").is_none());
    }

    #[test]
    fn hex_display_uppercase() {
        let c = HexColor {
            r: 0x31,
            g: 0x57,
            b: 0xD5,
        };
        assert_eq!(c.to_string(), "#3157D5");
    }

    // -- Contrast --

    #[test]
    fn black_white_contrast() {
        let black = HexColor { r: 0, g: 0, b: 0 };
        let white = HexColor {
            r: 255,
            g: 255,
            b: 255,
        };
        let ratio = black.contrast_ratio(&white);
        // WCAG defines 21:1 for pure black/white.
        assert!((ratio - 21.0).abs() < 0.05, "got {ratio}");
    }

    #[test]
    fn same_color_contrast_is_one() {
        let c = HexColor {
            r: 0x80,
            g: 0x80,
            b: 0x80,
        };
        let ratio = c.contrast_ratio(&c);
        assert!((ratio - 1.0).abs() < 0.001);
    }

    #[test]
    fn default_colors_meet_contrast() {
        let s = Settings::default();
        assert_eq!(s.theme, ThemeMode::System);
        // Default system mode does not validate stored custom colors since system manages colors.
        let errs = s.validate();
        assert!(errs.is_empty(), "default settings must validate: {errs:?}");

        // When applied to Light theme, royal-blue accent (#3157D5) and dark text (#171A23)
        // both meet the contrast requirements on #F7F8FC.
        let light_surf = HexColor::parse(LIGHT_SURFACE_HEX).unwrap();
        assert!(s.accent_color.contrast_ratio(&light_surf) >= MIN_CONTRAST_LARGE);
        assert!(s.text_color.contrast_ratio(&light_surf) >= MIN_CONTRAST_NORMAL);
    }

    // -- Validation: defaults --

    #[test]
    fn defaults_are_valid() {
        assert!(Settings::default().validate().is_empty());
    }

    // -- Validation: contrast --

    #[test]
    fn low_contrast_fails() {
        // Low contrast against Light theme surface (#F7F8FC).
        let light_settings = Settings {
            theme: ThemeMode::Light,
            accent_color: HexColor::parse("#F6F7FB").unwrap(),
            text_color: HexColor::parse("#E0E0E0").unwrap(),
            ..Settings::default()
        };
        let errs = light_settings.validate();
        assert!(errs.iter().any(|e| matches!(
            e,
            ValidationError::InsufficientSurfaceContrast { target, .. } if target == "accent"
        )));
        assert!(errs.iter().any(|e| matches!(
            e,
            ValidationError::InsufficientSurfaceContrast { target, .. } if target == "text"
        )));

        // Low contrast against Dark theme surface (#17191F).
        let dark_settings = Settings {
            theme: ThemeMode::Dark,
            accent_color: HexColor::parse("#181A21").unwrap(),
            text_color: HexColor::parse("#20232A").unwrap(),
            ..Settings::default()
        };
        let dark_errs = dark_settings.validate();
        assert!(dark_errs.iter().any(|e| matches!(
            e,
            ValidationError::InsufficientSurfaceContrast { target, .. } if target == "accent"
        )));
        assert!(dark_errs.iter().any(|e| matches!(
            e,
            ValidationError::InsufficientSurfaceContrast { target, .. } if target == "text"
        )));

        // In System mode, stored custom colors are not applied and thus not rejected.
        let system_settings = Settings {
            theme: ThemeMode::System,
            accent_color: HexColor::parse("#F6F7FB").unwrap(),
            text_color: HexColor::parse("#E0E0E0").unwrap(),
            ..Settings::default()
        };
        assert!(system_settings.validate().is_empty());
    }
    // -- Validation: shortcuts --

    #[test]
    fn duplicate_shortcut_fails() {
        let mut s = Settings::default();
        s.shortcuts.insert("action_a".into(), "<Ctrl>x".into());
        s.shortcuts.insert("action_b".into(), "<Ctrl>x".into());
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::DuplicateShortcut { .. }))
        );
    }

    // -- Validation: concurrency --

    #[test]
    fn concurrency_zero_fails() {
        let s = Settings {
            concurrency: 0,
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ConcurrencyOutOfRange { value: 0 }))
        );
    }

    #[test]
    fn concurrency_65_fails() {
        let s = Settings {
            concurrency: 65,
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::ConcurrencyOutOfRange { value: 65 }))
        );
    }

    #[test]
    fn concurrency_boundary_valid() {
        let mut s = Settings {
            concurrency: 1,
            ..Settings::default()
        };
        assert!(
            !s.validate()
                .iter()
                .any(|e| matches!(e, ValidationError::ConcurrencyOutOfRange { .. }))
        );
        s.concurrency = 64;
        assert!(
            !s.validate()
                .iter()
                .any(|e| matches!(e, ValidationError::ConcurrencyOutOfRange { .. }))
        );
    }

    // -- Validation: history limit --

    #[test]
    fn history_limit_zero_fails() {
        let s = Settings {
            history_limit: 0,
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::HistoryLimitOutOfRange { .. }))
        );
    }

    #[test]
    fn history_limit_above_max_fails() {
        let s = Settings {
            history_limit: 100_001,
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::HistoryLimitOutOfRange { .. }))
        );
    }

    // -- Validation: naming template --

    #[test]
    fn empty_template_fails() {
        let s = Settings {
            naming_template: String::new(),
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::InvalidNamingTemplate { .. }))
        );
    }

    #[test]
    fn template_without_name_fails() {
        let s = Settings {
            naming_template: "output".into(),
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.iter()
                .any(|e| matches!(e, ValidationError::InvalidNamingTemplate { .. }))
        );
    }

    #[test]
    fn template_with_name_valid() {
        let s = Settings {
            naming_template: "{name}_converted".into(),
            ..Settings::default()
        };
        assert!(
            !s.validate()
                .iter()
                .any(|e| matches!(e, ValidationError::InvalidNamingTemplate { .. }))
        );
    }

    // -- Serde round-trip --

    #[test]
    fn serde_round_trip() {
        let original = Settings::default();
        let toml_str = toml::to_string_pretty(&original).expect("serialize");
        let loaded: Settings = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(original, loaded);
    }

    #[test]
    fn serde_custom_values_round_trip() {
        let s = Settings {
            theme: ThemeMode::Dark,
            accent_color: HexColor {
                r: 0x00,
                g: 0x00,
                b: 0x00,
            },
            text_color: HexColor {
                r: 0xFF,
                g: 0xFF,
                b: 0xFF,
            },
            wheel_mode: WheelMode::Toggle,
            collision_policy: CollisionPolicy::Ask,
            compression_preset: CompressionPreset::Max,
            concurrency: 8,
            animations_enabled: false,
            history_enabled: false,
            history_limit: 500,
            notifications_enabled: false,
            output_directory: "/tmp/entropy-out".into(),
            naming_template: "{name}_processed".into(),
            ..Settings::default()
        };

        let toml_str = toml::to_string_pretty(&s).expect("serialize");
        let loaded: Settings = toml::from_str(&toml_str).expect("deserialize");
        assert_eq!(s, loaded);
    }

    #[test]
    fn deserialize_missing_fields_uses_defaults() {
        let partial = r#"
theme = "dark"
concurrency = 2
"#;
        let s: Settings = toml::from_str(partial).expect("deserialize partial");
        assert_eq!(s.theme, ThemeMode::Dark);
        assert_eq!(s.concurrency, 2);
        // All other fields should be defaults.
        assert_eq!(s.wheel_mode, WheelMode::Hold);
        assert_eq!(s.collision_policy, CollisionPolicy::Rename);
        assert_eq!(s.compression_preset, CompressionPreset::Balanced);
    }

    #[test]
    fn malformed_toml_returns_parse_error() {
        let bad = "this is not [ valid toml";
        let result = toml::from_str::<Settings>(bad);
        assert!(result.is_err());
    }

    // -- ConfigStore persistence --

    #[test]
    fn store_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let store = ConfigStore::at(&path);

        // No file → defaults.
        let loaded = store.load().expect("load missing");
        assert_eq!(loaded, Settings::default());

        // Save and reload.
        store.save(&loaded).expect("save");
        let reloaded = store.load().expect("reload");
        assert_eq!(loaded, reloaded);
    }

    #[test]
    fn store_creates_parent_dirs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a").join("b").join("settings.toml");
        let store = ConfigStore::at(&path);

        store
            .save(&Settings::default())
            .expect("save with parent creation");
        assert!(path.exists());
    }

    #[test]
    fn store_rejects_invalid_settings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::at(dir.path().join("settings.toml"));

        let s = Settings {
            concurrency: 0, // invalid
            ..Settings::default()
        };
        let err = store.save(&s);
        assert!(matches!(err, Err(ConfigError::Validation { .. })));
        // File must not have been created.
        assert!(!store.path().exists());
    }

    #[test]
    fn store_malformed_file_returns_error_without_destroying() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let bad_content = "not valid [[[ toml";
        std::fs::write(&path, bad_content).expect("write bad");

        let store = ConfigStore::at(&path);
        let err = store.load();
        assert!(matches!(err, Err(ConfigError::Parse(_))));

        // Original bad file must still be on disk, unmodified.
        let on_disk = std::fs::read_to_string(&path).expect("read back");
        assert_eq!(on_disk, bad_content);
    }

    #[test]
    fn store_preserves_custom_settings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ConfigStore::at(dir.path().join("settings.toml"));

        let s = Settings {
            theme: ThemeMode::Light,
            accent_color: HexColor {
                r: 0x31,
                g: 0x57,
                b: 0xD5,
            },
            text_color: HexColor {
                r: 0x17,
                g: 0x1A,
                b: 0x23,
            },
            wheel_mode: WheelMode::Toggle,
            concurrency: 16,
            history_limit: 50_000,
            naming_template: "prefix_{name}_suffix".into(),
            ..Settings::default()
        };
        store.save(&s).expect("save custom");
        let loaded = store.load().expect("load custom");
        assert_eq!(s, loaded);
    }

    #[cfg(unix)]
    #[test]
    fn store_sets_restrictive_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.toml");
        let store = ConfigStore::at(&path);

        store.save(&Settings::default()).expect("save");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "file should be owner-only: {mode:o}");
    }

    #[test]
    fn default_location_has_expected_filename() {
        let store = ConfigStore::default_location();
        assert_eq!(
            store.path().file_name().and_then(|n| n.to_str()),
            Some("settings.toml")
        );
    }

    // -- Multiple validation errors --

    #[test]
    fn multiple_errors_reported() {
        let s = Settings {
            theme: ThemeMode::Light,
            concurrency: 0,
            history_limit: 0,
            naming_template: String::new(),
            // Low contrast on light surface (#F7F8FC).
            accent_color: HexColor::parse("#F6F7FB").unwrap(),
            text_color: HexColor::parse("#E0E0E0").unwrap(),
            ..Settings::default()
        };
        let errs = s.validate();
        assert!(
            errs.len() >= 4,
            "expected at least 4 errors, got {}",
            errs.len()
        );
    }
}
