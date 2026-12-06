// SPDX-License-Identifier: AGPL-3.0-or-later
//! Frontend-independent desktop integration for Entropy.
//!
//! Owns everything the application does outside its toolkit: private-engine
//! job execution, content detection, and the native hold/drag triggers. Both
//! the GTK application and the Tauri application drive this crate. Native desktop
//! APIs live here behind platform guards; GTK and libadwaita remain frontend-only.

pub mod desktop_trigger;
pub mod engine;
pub mod file_ops;
#[cfg(unix)]
pub mod hyprland;
pub mod launch;
pub mod notification;
pub mod obex;
pub mod platform;
pub mod processing;
pub mod selection;
pub mod share;
pub mod terminal;

pub use processing::ProcessingService;
pub use selection::{detect_files, detect_selection};
