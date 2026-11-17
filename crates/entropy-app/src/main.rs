// SPDX-License-Identifier: AGPL-3.0-or-later
//! Entropy — native desktop file tool for Linux and Windows.
// Release builds on Windows use the GUI subsystem so no console window opens.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod desktop_trigger;
mod file_actions;
mod floating_shelf;
mod image_editor;
mod metadata_editor;
#[cfg(any(windows, test))]
mod obex;
mod operation_dialog;
mod overlay;
mod pdf_organizer;
mod platform;
mod processing;
mod selection;
mod settings;
mod sound;
mod tray;
mod wheel;

use adw::prelude::*;
use gtk::glib;

/// Release builds use the GUI subsystem and start without a console. For the
/// commands that print, attach to the launching terminal (if any) so their
/// output is visible; redirected standard handles are left untouched.
#[cfg(windows)]
fn attach_parent_console() {
    use std::os::windows::io::IntoRawHandle as _;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };

    // SAFETY: plain Win32 console calls; the opened console handle is leaked
    // on purpose because it becomes the process standard handle.
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let unset = GetStdHandle(which)
                .map(|handle| handle.0.is_null() || handle.is_invalid())
                .unwrap_or(true);
            if !unset {
                continue;
            }
            if let Ok(console) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
                let _ = SetStdHandle(which, HANDLE(console.into_raw_handle()));
            }
        }
    }
}

fn main() -> glib::ExitCode {
    if let Some(code) = entropy_engine::pdf::run_pdf_worker_from_env() {
        std::process::exit(code);
    }
    let args: Vec<_> = std::env::args_os().collect();
    #[cfg(windows)]
    if args.iter().skip(1).any(|arg| {
        matches!(
            arg.to_str(),
            Some("--help" | "-h" | "--version" | "-V" | "--install-service-menus")
        )
    }) {
        attach_parent_console();
    }
    if args.len() == 2 && (args[1] == "--help" || args[1] == "-h") {
        println!(
            "Usage: entropy [--daemon | --settings | --onboarding]\n\
             \x20      entropy [--overlay --wheel conversion|tools|actions -- FILE…]\n\
             \x20      entropy --install-service-menus\n\
             \x20      entropy [FILE…]"
        );
        return glib::ExitCode::SUCCESS;
    }
    if args.len() == 2 && (args[1] == "--version" || args[1] == "-V") {
        println!(
            "entropy {} ({})",
            env!("CARGO_PKG_VERSION"),
            env!("ENTROPY_BUILD_COMMIT")
        );
        return glib::ExitCode::SUCCESS;
    }

    let app = app::build_app();
    app.run()
}

#[cfg(test)]
#[test]
#[ignore = "subprocess entrypoint for the isolated PDF parser"]
fn entropy_pdf_worker_entry() {
    std::process::exit(
        entropy_engine::pdf::run_pdf_worker_from_env().expect("PDF worker environment"),
    );
}
