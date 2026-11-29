// SPDX-License-Identifier: AGPL-3.0-or-later
//! Desktop trigger primitives: native KDE Plasma/X11 on Linux, Windows 10/11 on Windows.
//!
//! Detection lives in `entropy-desktop`; this module adds the GTK presentation
//! adapter and the GTK-only window geometry helper.

#[cfg(unix)]
pub use entropy_desktop::desktop_trigger::atspi;
pub use entropy_desktop::desktop_trigger::paths;
#[cfg(unix)]
pub use entropy_desktop::desktop_trigger::state_machine;
#[cfg(unix)]
pub use entropy_desktop::desktop_trigger::trigger;
#[cfg(unix)]
pub use entropy_desktop::desktop_trigger::x11;

pub mod daemon;
pub mod window;
