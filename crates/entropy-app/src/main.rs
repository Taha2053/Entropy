// SPDX-License-Identifier: AGPL-3.0-or-later
//! Entropy — native desktop file tool for Linux.

mod app;
mod desktop_trigger;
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
