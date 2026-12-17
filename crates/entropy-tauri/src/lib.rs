// SPDX-License-Identifier: AGPL-3.0-or-later
//! Entropy Tauri application: window creation, tray, trigger wiring, commands.

mod actions;
mod commands;
mod cursor;
mod floating_shelf;
#[cfg(feature = "frame-diagnostics")]
mod frame_diagnostics;
mod history;
mod image_editor;
mod instance;
mod metadata_editor;
mod native_clipboard;
mod native_file_actions;
mod native_share;
mod native_window;
mod notifications;
mod operation_dialogs;
mod operation_preview;
mod pdf_organizer;
mod settings_commands;
mod shortcuts;
mod sound;
mod startup;
mod state;
mod tool_window;
mod trigger;
#[cfg(target_os = "linux")]
mod wayland;
mod wheel;
#[cfg(windows)]
mod wheel_drop_win32;

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{Emitter, Manager, WindowEvent};

use state::AppState;

pub fn run() {
    // Entropy draws its own UI; a user GTK theme (GTK_THEME) only reaches the
    // transparent GTK windows hosting it and can paint their backgrounds.
    #[cfg(target_os = "linux")]
    // SAFETY: first statement of the process's Rust code, before any thread exists.
    unsafe {
        std::env::remove_var("GTK_THEME");
    }
    let args: Vec<_> = std::env::args_os().collect();
    if args.len() == 2 && args[1] == "--version" {
        println!("entropy {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.len() == 2 && args[1] == "--help" {
        println!(
            "Entropy {}\n\n--daemon\n--settings\n--onboarding\n--overlay [--wheel conversion|tools|actions] -- FILE...\n--install-service-menus\n--version",
            env!("CARGO_PKG_VERSION")
        );
        return;
    }
    let invocation = instance::Invocation {
        args,
        cwd: std::env::current_dir().unwrap_or_else(|error| {
            eprintln!("entropy: cannot read working directory: {error}");
            std::process::exit(1);
        }),
    };
    let command = startup::parse(&invocation).unwrap_or_else(|error| {
        eprintln!("entropy: {error}");
        std::process::exit(1);
    });
    if matches!(
        command,
        entropy_desktop::launch::LaunchCommand::InstallServiceMenus
    ) {
        match entropy_desktop::platform::install_desktop_service_menus() {
            Ok(path) => println!("Installed desktop integration at: {}", path.display()),
            Err(error) => {
                eprintln!("entropy: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    let primary = match instance::claim_or_forward(&invocation) {
        Ok(instance::Instance::Forwarded) => return,
        Ok(instance::Instance::Primary(primary)) => primary,
        Err(error) => {
            eprintln!("entropy: {error}");
            std::process::exit(1);
        }
    };
    let (app_state, settings_notice) = AppState::load();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(app_state)
        .manage(startup::LaunchState::default())
        .manage(metadata_editor::MetadataEditorState::default())
        .manage(operation_dialogs::OperationDialogState::default())
        .manage(image_editor::ImageEditorState::default())
        .manage(pdf_organizer::PdfOrganizerState::default())
        .manage(floating_shelf::ShelfState::default())
        .manage(history::HistoryState::default())
        .manage(shortcuts::ShortcutState::default())
        .setup(move |app| {
            #[cfg(feature = "frame-diagnostics")]
            frame_diagnostics::install(app.handle())?;
            let handle = app.handle().clone();
            let app_state = handle.state::<AppState>();
            if let Some(message) = &settings_notice {
                actions::status_error(&handle, message);
            }
            let mut settings = app_state.settings();
            if app_state.first_run {
                if let Err(error) = entropy_desktop::platform::set_autostart_enabled(true) {
                    eprintln!("entropy: launch at login: {error}");
                    settings.autostart_enabled = false;
                    *app_state.settings.lock().expect("settings lock") = settings.clone();
                }
                if let Err(error) = app_state.config.save(&settings) {
                    eprintln!("entropy: save first-run settings: {error}");
                }
            }
            // Keep the managed Hyprland block current (new installs, moved launcher).
            #[cfg(target_os = "linux")]
            if let Err(error) = entropy_desktop::hyprland::sync(settings.autostart_enabled) {
                eprintln!("entropy: Hyprland integration: {error}");
            }
            wheel::create_window(app.handle(), &settings)?;
            install_tray(app)?;
            state::start_processing(app.handle().clone());
            trigger::start(app.handle());
            startup::start(app.handle(), primary, command).map_err(std::io::Error::other)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            startup::requested_main_section,
            native_window::titlebar_maximize_rect,
            wheel::wheel_standalone_input,
            floating_shelf::shelf_state,
            floating_shelf::shelf_rendered,
            floating_shelf::shelf_interact,
            floating_shelf::shelf_remove,
            floating_shelf::shelf_clear,
            floating_shelf::shelf_cycle_pin,
            floating_shelf::shelf_begin_drag,
            floating_shelf::shelf_thumbnail,
            history::open_job_output,
            commands::app_info,
            commands::get_settings,
            commands::default_settings,
            commands::save_settings,
            settings_commands::configurable_actions,
            settings_commands::choose_output_directory,
            settings_commands::desktop_trigger_status,
            commands::hide_wheel,
            commands::change_wheel_category,
            wheel::wheel_ready,
            wheel::wheel_report_tabs,
            wheel::wheel_thumbnail,
            metadata_editor::metadata_payload,
            metadata_editor::metadata_ready,
            metadata_editor::metadata_cancel,
            metadata_editor::metadata_submit,
            operation_dialogs::operation_payload,
            operation_dialogs::operation_ready,
            operation_dialogs::operation_cancel,
            operation_dialogs::operation_submit,
            operation_preview::operation_image_preview,
            operation_preview::operation_media_info,
            operation_preview::operation_media_frame,
            image_editor::image_editor_payload,
            image_editor::image_editor_preview,
            image_editor::image_editor_ready,
            image_editor::image_editor_cancel,
            image_editor::image_editor_submit,
            pdf_organizer::pdf_organizer_payload,
            pdf_organizer::pdf_organizer_ready,
            pdf_organizer::pdf_organizer_select,
            pdf_organizer::pdf_organizer_edit,
            pdf_organizer::pdf_organizer_move,
            pdf_organizer::pdf_organizer_add,
            pdf_organizer::pdf_organizer_password,
            pdf_organizer::pdf_organizer_skip_imports,
            pdf_organizer::pdf_organizer_export,
            pdf_organizer::pdf_organizer_split,
            pdf_organizer::pdf_organizer_thumbnail,
            commands::set_triggers_paused,
            commands::cancel_job,
            commands::cancel_all_jobs,
            commands::job_history,
            commands::clear_history,
            shortcuts::resolve_shortcuts,
            shortcuts::run_local_shortcut,
        ])
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                match window.label() {
                    // The wheel is never destroyed; it is hidden and reused.
                    "wheel" => {
                        api.prevent_close();
                        wheel::dismiss(window.app_handle());
                    }
                    // Closing the main window keeps the trigger running in the tray.
                    "main" => {
                        api.prevent_close();
                        discard_and_hide_main(window.app_handle());
                    }
                    _ => {}
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Entropy")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                startup::stop(app);
                native_share::shutdown();
                sound::shutdown();
            }
        });
}

struct PauseMenu(MenuItem<tauri::Wry>);

fn pause_label(paused: bool) -> &'static str {
    if paused {
        "Resume"
    } else {
        "Pause wheel triggers"
    }
}

fn tray_tooltip(paused: bool) -> &'static str {
    if paused {
        "Entropy — paused"
    } else {
        "Entropy"
    }
}

/// Draw a high-contrast pause badge on the bundled icon, including Windows'
/// DPI-specific resource. The original window icon stays untouched.
fn tray_image(app: &tauri::AppHandle, paused: bool) -> tauri::Result<tauri::image::Image<'_>> {
    let icon = app
        .default_window_icon()
        .ok_or_else(|| tauri::Error::AssetNotFound("default window icon".into()))?;
    if !paused {
        return Ok(icon.clone());
    }
    let (width, height) = (icon.width(), icon.height());
    let mut rgba = icon.rgba().to_vec();
    let radius = (width.min(height) * 5 / 16) as i32;
    for y in -radius..radius {
        for x in -radius..radius {
            let distance = x * x + y * y;
            if distance > radius * radius {
                continue;
            }
            let bars = (radius / 5..=radius / 2).contains(&x.abs()) && y.abs() <= radius * 3 / 5;
            let rim = distance >= (radius * 9 / 10).pow(2);
            let value = if bars || rim { 255 } else { 0 };
            let row = height - (radius - y) as u32;
            let col = width - (radius - x) as u32;
            let offset = ((row * width + col) * 4) as usize;
            rgba[offset..offset + 4].copy_from_slice(&[value, value, value, 255]);
        }
    }
    Ok(tauri::image::Image::new_owned(rgba, width, height))
}

fn set_tray_tooltip(tray: &TrayIcon, paused: bool) -> tauri::Result<()> {
    let text = tray_tooltip(paused);
    // Tauri's GTK tooltip is a no-op, and set_title changes the panel label.
    // Set the StatusNotifier Title used by Ayatana hosts for hover text.
    #[cfg(target_os = "linux")]
    return tray.with_inner_tray_icon(move |inner| {
        // SAFETY: tray-icon keeps the indicator alive on this GTK thread.
        // libappindicator's handle wraps a GObject pointer; borrow a temporary
        // handle without moving, mutating or dropping the tray's Rust wrapper.
        let mut indicator = std::mem::ManuallyDrop::new(unsafe { inner.app_indicator().read() });
        indicator.set_title(text);
    });
    #[cfg(not(target_os = "linux"))]
    tray.set_tooltip(Some(text))
}

fn update_tray(app: &tauri::AppHandle, paused: bool) -> tauri::Result<()> {
    app.state::<PauseMenu>().0.set_text(pause_label(paused))?;
    if let Some(tray) = app.tray_by_id("entropy-tray") {
        set_tray_tooltip(&tray, paused)?;
        tray.set_icon(Some(tray_image(app, paused)?))?;
    }
    Ok(())
}

fn install_tray(app: &mut tauri::App) -> tauri::Result<()> {
    let paused = app.state::<AppState>().is_paused();
    let open = MenuItem::with_id(app, "open", "Open Entropy", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", pause_label(paused), true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Entropy", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &pause, &separator, &quit])?;

    app.manage(PauseMenu(pause));
    let tray = TrayIconBuilder::with_id("entropy-tray")
        .icon(tray_image(app.handle(), paused)?)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main(app),
            "pause" => {
                let paused = {
                    let state = app.state::<AppState>();
                    !state.is_paused()
                };
                if let Err(error) = commands::set_triggers_paused(app.clone(), paused) {
                    actions::status_error(
                        app,
                        &format!("Could not change wheel triggers: {error}"),
                    );
                }
            }
            "quit" => {
                // Keep the event loop available while native workers drain UI replies.
                let handle = app.clone();
                std::thread::spawn(move || {
                    startup::stop(&handle);
                    native_share::shutdown();
                    sound::shutdown();
                    trigger::stop(&handle);
                    let processing = handle
                        .state::<AppState>()
                        .processing
                        .lock()
                        .expect("processing lock")
                        .clone();
                    if let Some(service) = processing {
                        service.shutdown();
                    }
                    handle.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let tauri::tray::TrayIconEvent::DoubleClick { .. } = event {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    set_tray_tooltip(&tray, paused)
}

/// Closing or cancelling the main window discards unsaved settings edits and
/// keeps the tray daemon running.
pub(crate) fn discard_and_hide_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.emit("settings:discard", ());
        let _ = window.hide();
    }
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        if let Err(error) = native_window::present(&window) {
            show_error_dialog(app, "Could not open Entropy", &error);
        }
        return;
    }
    if app
        .state::<AppState>()
        .main_opening
        .swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        return;
    }
    // WebView2 creation in an event handler can deadlock. Build from a worker;
    // the Tauri runtime marshals native work back onto its event loop.
    let handle = app.clone();
    let started = std::thread::Builder::new()
        .name("entropy-main-window".into())
        .spawn(move || {
            let created = handle
                .config()
                .app
                .windows
                .iter()
                .find(|config| config.label == "main")
                .ok_or_else(|| "Main window configuration is missing".to_string())
                .and_then(|config| {
                    tauri::WebviewWindowBuilder::from_config(&handle, config)
                        .and_then(|builder| builder.build())
                        .map_err(|error| error.to_string())
                });
            handle
                .state::<AppState>()
                .main_opening
                .store(false, std::sync::atomic::Ordering::Release);
            match created {
                Ok(window) => {
                    if let Err(error) = native_window::present(&window) {
                        show_error_dialog(&handle, "Could not open Entropy", &error);
                    }
                }
                Err(error) => show_error_dialog(&handle, "Could not open Entropy", &error),
            }
        });
    if let Err(error) = started {
        app.state::<AppState>()
            .main_opening
            .store(false, std::sync::atomic::Ordering::Release);
        show_error_dialog(app, "Could not open Entropy", &error.to_string());
    }
}

fn show_error_dialog(app: &tauri::AppHandle, title: &'static str, error: &str) {
    eprintln!("{title}: {error:?}");
    #[cfg(target_os = "linux")]
    {
        let message = error.to_owned();
        if let Err(error) = app.run_on_main_thread(move || {
            use gtk::prelude::*;
            let dialog = gtk::MessageDialog::builder()
                .title(title)
                .message_type(gtk::MessageType::Error)
                .buttons(gtk::ButtonsType::Close)
                .text(message)
                .build();
            dialog.connect_response(|dialog, _| {
                // SAFETY: this is a main-thread-owned native alert with no
                // retained child-widget references or post-destroy widget use.
                unsafe { dialog.destroy() };
            });
            dialog.show_all();
            if let Err(error) = native_window::present_native(dialog.upcast_ref()) {
                eprintln!("Could not activate the native error dialog: {error}");
            }
        }) {
            eprintln!("Could not schedule the native error dialog: {error}");
        }
    }
    #[cfg(windows)]
    {
        use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
        app.dialog()
            .message(error)
            .title(title)
            .kind(MessageDialogKind::Error)
            .show(|_| {});
    }
}
