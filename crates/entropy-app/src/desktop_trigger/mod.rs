#![allow(clippy::collapsible_if)]
#![allow(clippy::unnecessary_map_or)]
#![allow(clippy::if_same_then_else)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::manual_range_contains)]
#![allow(clippy::field_reassign_with_default)]
#![allow(clippy::needless_return)]
#![allow(clippy::type_complexity)]
#![allow(clippy::single_match)]
#![allow(clippy::large_enum_variant)]
#![allow(clippy::doc_lazy_continuation)]
#![allow(clippy::wrong_self_convention)]
#![allow(clippy::collapsible_match)]
#![allow(clippy::redundant_closure)]
#![allow(clippy::map_identity)]
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Desktop trigger primitives: native KDE Plasma/X11 on Linux, Windows 10/11 on Windows.

#[cfg(unix)]
pub mod atspi;
#[cfg(unix)]
pub mod daemon;
#[cfg(windows)]
#[path = "win_daemon.rs"]
pub mod daemon;
pub mod paths;
pub mod state_machine;
pub mod trigger;
pub mod window;
#[cfg(unix)]
pub mod x11;
#[cfg(unix)]
pub mod xdnd;
