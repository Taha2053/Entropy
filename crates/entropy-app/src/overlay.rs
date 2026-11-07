// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dedicated frameless radial wheel overlay window for desktop file-manager integration.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use entropy_core::capabilities::{WheelAction, WheelCategory, wheel_items_for_category};
use entropy_core::config::ConfigStore;
use entropy_core::jobs::JobStatus;
use gtk::{gdk, glib};

use crate::app::{
    StatusModel, apply_theme, detect_files_helper, engine_install_root, execute_file_action,
    execute_wheel_action,
};
use crate::platform::NotificationController;
use crate::processing::ProcessingService;
use crate::selection::SelectionModel;
use crate::wheel::RadialWheel;

/// Build and display the dedicated radial overlay window.
pub fn build_overlay_window(
    app: &adw::Application,
    initial_category: WheelCategory,
    paths: &[PathBuf],
) {
    let detected = detect_files_helper(paths);
    let config_store = Rc::new(ConfigStore::default_location());
    let initial_settings = config_store.load().unwrap_or_default();
    let settings = Rc::new(RefCell::new(initial_settings));

    apply_theme(&settings.borrow());

    let status = StatusModel::new();
    let selection = SelectionModel::new();
    selection.set_paths(paths.to_vec());

    let processing = match engine_install_root().and_then(|root| {
        ProcessingService::new(
            root,
            settings.borrow().concurrency as usize,
            settings.borrow().history_limit as usize,
        )
        .map_err(|error| error.to_string())
    }) {
        Ok(service) => Some(Rc::new(service)),
        Err(msg) => {
            status.set_fatal(format!("Processing engines unavailable: {msg}"));
            None
        }
    };

    let processing_poll_active = Rc::new(Cell::new(false));
    let notifications = NotificationController::new(app, settings.borrow().notifications_enabled);

    let wheel_size = settings.borrow().wheel_size as i32;
    // Frameless fallback overlay. The file-manager action provides exact paths;
    // the compositor still owns placement.
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Entropy Radial Overlay")
        .default_width(wheel_size + 48)
        .default_height(wheel_size + 48)
        .resizable(false)
        .decorated(false)
        .css_classes(["entropy-overlay-window"])
        .build();

    let wheel = Rc::new(RadialWheel::new());
    wheel.set_visual_options(
        settings.borrow().wheel_size,
        settings.borrow().wheel_opacity,
        settings.borrow().animations_enabled,
    );
    let first_name = paths
        .first()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str());
    wheel.set_selection_context(first_name, paths.len());
    let current_category = Rc::new(Cell::new(initial_category));

    // Populate initial category
    let items = wheel_items_for_category(initial_category, &detected);
    wheel.set_wheel_items(initial_category, items);

    // Root container
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .css_classes(["entropy-overlay-container"])
        .build();

    let wheel_widget = wheel.widget();
    wheel_widget.set_size_request(wheel_size, wheel_size);
    container.append(wheel_widget);

    let hud = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .css_classes(["overlay-hud"])
        .visible(false)
        .build();
    let hud_label = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["overlay-hud-label"])
        .build();
    let hud_progress = gtk::ProgressBar::builder().show_text(false).build();
    let show_output = gtk::Button::builder()
        .label("Show in folder")
        .css_classes(["flat"])
        .visible(false)
        .build();
    hud.append(&hud_label);
    hud.append(&hud_progress);
    hud.append(&show_output);
    container.append(&hud);

    let output_folder = Rc::new(RefCell::new(None::<PathBuf>));
    {
        let output_folder = output_folder.clone();
        show_output.connect_clicked(move |_| {
            let Some(folder) = output_folder.borrow().clone() else {
                return;
            };
            let file = gtk::gio::File::for_path(folder);
            let _ = gtk::gio::AppInfo::launch_default_for_uri(
                &file.uri(),
                None::<&gtk::gio::AppLaunchContext>,
            );
        });
    }
    {
        let hud = hud.clone();
        let label = hud_label.clone();
        let progress = hud_progress.clone();
        let show = show_output.clone();
        let output_folder = output_folder.clone();
        status.connect_changed(move |state| {
            hud.set_visible(true);
            if let Some(error) = &state.fatal_error {
                label.set_label(error);
                label.add_css_class("error");
                progress.set_visible(false);
                show.set_visible(false);
                return;
            }
            label.remove_css_class("error");
            if let Some(job) = state.jobs.last() {
                progress.set_visible(matches!(
                    job.status,
                    JobStatus::Pending | JobStatus::Running
                ));
                progress.set_fraction(job.progress.fraction.clamp(0.0, 1.0));
                match job.status {
                    JobStatus::Pending | JobStatus::Running => {
                        label.set_label(&format!("{} in progress", job.label));
                        show.set_visible(false);
                    }
                    JobStatus::Completed => {
                        label.set_label(&format!("{} finished", job.label));
                        if let Some(folder) = job.outputs.first().and_then(|path| path.parent()) {
                            *output_folder.borrow_mut() = Some(folder.to_path_buf());
                            show.set_visible(true);
                        }
                    }
                    JobStatus::Failed | JobStatus::Cancelled => {
                        let detail = job.errors.first().map_or_else(
                            || "No output was written".to_owned(),
                            ToString::to_string,
                        );
                        label.set_label(&format!("{}: {detail}", job.label));
                        label.add_css_class("error");
                        show.set_visible(false);
                    }
                }
            } else if let Some(info) = &state.info_message {
                label.set_label(info);
                progress.set_visible(false);
                show.set_visible(false);
            }
        });
    }
    window.set_content(Some(&container));

    // Wire wheel activation to the embedded non-blocking status HUD.
    let paths_clone = paths.to_vec();
    let status_clone = status.clone();
    let selection_clone = selection.clone();
    let proc_clone = processing.clone();
    let poll_clone = processing_poll_active.clone();
    let notif_clone = notifications.clone();
    let sett_clone = settings.clone();
    let action_parent = window.clone();
    let activated = Rc::new(Cell::new(false));

    wheel.connect_action_activate(move |action| {
        if activated.replace(true) {
            return;
        }

        match action {
            WheelAction::FileAction(file_action) => {
                execute_file_action(
                    file_action,
                    &paths_clone,
                    &status_clone,
                    &sett_clone.borrow(),
                );
            }
            other => execute_wheel_action(
                other,
                &paths_clone,
                Some(&action_parent),
                &status_clone,
                &selection_clone,
                proc_clone.as_ref(),
                &poll_clone,
                &notif_clone,
                &sett_clone,
            ),
        }
    });

    let win_cancel = window.downgrade();
    wheel.connect_cancel(move || {
        if let Some(win) = win_cancel.upgrade() {
            win.close();
        }
    });

    // Wire keyboard controller: Escape to abort, Shift/Ctrl/Alt to switch category
    let key_ctrl = gtk::EventControllerKey::new();
    let win_key = window.downgrade();
    let switch_category = {
        let cat_cell = current_category.clone();
        let det_clone = detected.clone();
        let wh_clone = wheel.clone();
        move |modifiers: gdk::ModifierType, keyval: Option<gdk::Key>| {
            let mut new_cat = None;
            if modifiers.contains(gdk::ModifierType::SHIFT_MASK)
                || keyval == Some(gdk::Key::Shift_L)
                || keyval == Some(gdk::Key::Shift_R)
            {
                new_cat = Some(WheelCategory::Conversion);
            } else if modifiers.contains(gdk::ModifierType::CONTROL_MASK)
                || keyval == Some(gdk::Key::Control_L)
                || keyval == Some(gdk::Key::Control_R)
            {
                new_cat = Some(WheelCategory::ProcessingTools);
            } else if modifiers.contains(gdk::ModifierType::ALT_MASK)
                || keyval == Some(gdk::Key::Alt_L)
                || keyval == Some(gdk::Key::Alt_R)
            {
                new_cat = Some(WheelCategory::FileActions);
            }

            if let Some(cat) = new_cat.filter(|&c| c != cat_cell.get()) {
                cat_cell.set(cat);
                let items = wheel_items_for_category(cat, &det_clone);
                wh_clone.set_wheel_items(cat, items);
            }
        }
    };

    let switch_c = switch_category.clone();
    key_ctrl.connect_key_pressed(move |_, keyval, _keycode, modifiers| {
        if keyval == gdk::Key::Escape {
            if let Some(win) = win_key.upgrade() {
                win.close();
            }
            return glib::Propagation::Stop;
        }

        switch_c(modifiers, Some(keyval));
        glib::Propagation::Proceed
    });

    key_ctrl.connect_modifiers(move |_, modifiers| {
        switch_category(modifiers, None);
        glib::Propagation::Proceed
    });

    window.add_controller(key_ctrl);

    // Auto-dismiss on click outside or focus loss
    let win_deact = window.downgrade();
    let was_active = Rc::new(Cell::new(false));
    let was_active_c = was_active.clone();
    window.connect_is_active_notify(move |win| {
        if win.is_active() {
            was_active_c.set(true);
        } else if was_active_c.get()
            && let Some(w) = win_deact.upgrade()
        {
            w.close();
        }
    });

    window.present();
    // Open wheel in hold or toggle mode
    let configured_mode = {
        let configured = settings.borrow();
        if configured.sticky_keys_mode {
            entropy_core::config::WheelMode::Toggle
        } else {
            configured.wheel_mode
        }
    };
    wheel.open(configured_mode);
    wheel.widget().grab_focus();
}
