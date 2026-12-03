// SPDX-License-Identifier: AGPL-3.0-or-later
//! Privacy boundary: raw device events are filtered at the read site. Only six
//! modifier keys, the primary button and pointer deltas reach the gesture
//! state machine. No typing, coordinates, or device identity leave the helper;
//! its private local socket carries only modifier state and gesture transitions.

#[cfg(target_os = "linux")]
mod linux;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    match linux::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("entropy-input: {error}");
            std::process::ExitCode::FAILURE
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("entropy-input: Linux input devices are required");
        std::process::ExitCode::FAILURE
    }
}
