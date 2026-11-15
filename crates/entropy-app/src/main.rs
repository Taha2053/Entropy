// SPDX-License-Identifier: AGPL-3.0-or-later
//! Entropy — native desktop file tool for Linux.

mod app;
mod desktop_trigger;
mod file_actions;
mod floating_shelf;
mod image_editor;
mod metadata_editor;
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

fn main() -> glib::ExitCode {
    if let Some(code) = entropy_engine::pdf::run_pdf_worker_from_env() {
        std::process::exit(code);
    }
    let args: Vec<_> = std::env::args_os().collect();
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
