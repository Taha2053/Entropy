// SPDX-License-Identifier: AGPL-3.0-or-later
//! Entropy — Tauri frontend entry point.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() {
    if let Some(code) = entropy_engine::pdf::run_pdf_worker_from_env() {
        std::process::exit(code);
    }
    entropy_tauri_lib::run();
}
