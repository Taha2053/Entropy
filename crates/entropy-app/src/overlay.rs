// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dedicated frameless radial wheel overlay window for desktop file-manager integration.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use entropy_core::capabilities::{WheelAction, WheelCategory, wheel_items_for_category};
use entropy_core::config::{CollisionPolicy as ConfigCollisionPolicy, ConfigStore, Settings};
use entropy_core::jobs::JobStatus;
use gtk::{gdk, glib};

use crate::app::{
    StatusModel, apply_theme, detect_files_helper, engine_install_root, execute_wheel_action,
};
use crate::desktop_trigger::trigger::wheel_local_point;
use crate::desktop_trigger::xdnd::validate_local_paths;
use crate::platform::NotificationController;
use crate::processing::ProcessingService;
use crate::selection::SelectionModel;
use crate::wheel::RadialWheel;

/// Reusable non-focus-stealing radial wheel session controlled by pointer polling or drag.
pub struct OverlaySession {
    window: adw::ApplicationWindow,
    wheel: Rc<RadialWheel>,
    current_category: Cell<WheelCategory>,
    detected_files: RefCell<Vec<entropy_core::detection::DetectedFile>>,
    selected_paths: RefCell<Vec<PathBuf>>,
    anchor: Cell<(i32, i32)>,
    drag_active: Cell<bool>,
    paths_ready: Cell<bool>,
    wheel_size: i32,
    status: StatusModel,
    selection: SelectionModel,
    processing: Option<Rc<ProcessingService>>,
    poll_active: Rc<Cell<bool>>,
    notifications: NotificationController,
    settings: Rc<RefCell<Settings>>,
    x11_client: RefCell<Option<crate::desktop_trigger::x11::X11Client>>,
}

impl OverlaySession {
    /// Create a new dormant overlay session attached to the given application.
    pub fn new(
        app: &adw::Application,
        settings: Rc<RefCell<Settings>>,
        processing: Option<Rc<ProcessingService>>,
        poll_active: Rc<Cell<bool>>,
        notifications: NotificationController,
    ) -> Rc<Self> {
        let wheel_size = settings.borrow().wheel_size as i32;
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Entropy Radial Overlay")
            .default_width(wheel_size)
            .default_height(wheel_size)
            .resizable(false)
            .decorated(false)
            .can_focus(false)
            .focusable(false)
            .focus_on_click(false)
            .css_classes(["entropy-overlay-window"])
            .build();

        let status = StatusModel::new();
        let selection = SelectionModel::new();
        let wheel = Rc::new(RadialWheel::new());
        {
            let current = settings.borrow();
            wheel.set_visual_options(
                current.wheel_size,
                current.wheel_opacity,
                current.animations_enabled,
                &current.accent_color,
            );
        }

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
                let has_content = state.fatal_error.is_some()
                    || state.jobs.last().is_some()
                    || state.info_message.is_some();
                hud.set_visible(has_content);
                if !has_content {
                    return;
                }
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
                            if let Some(folder) = job.outputs.first().and_then(|path| path.parent())
                            {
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

        let x11_client = crate::desktop_trigger::x11::X11Client::connect().ok();

        Rc::new(Self {
            window,
            wheel,
            current_category: Cell::new(WheelCategory::Conversion),
            detected_files: RefCell::new(Vec::new()),
            selected_paths: RefCell::new(Vec::new()),
            anchor: Cell::new((0, 0)),
            wheel_size,
            status,
            drag_active: Cell::new(false),
            paths_ready: Cell::new(false),
            selection,
            processing,
            poll_active,
            notifications,
            settings,
            x11_client: RefCell::new(x11_client),
        })
    }

    /// Display overlay centered at the given root pointer position without stealing focus.
    pub fn show_at(
        &self,
        root_x: i32,
        root_y: i32,
        category: WheelCategory,
        paths: &[PathBuf],
        detected: &[entropy_core::detection::DetectedFile],
    ) {
        self.drag_active.set(false);
        self.paths_ready.set(true);
        self.anchor.set((root_x, root_y));
        self.selected_paths.borrow_mut().clear();
        self.selected_paths.borrow_mut().extend_from_slice(paths);

        self.detected_files.borrow_mut().clear();
        self.detected_files.borrow_mut().extend_from_slice(detected);

        self.current_category.set(category);
        let items = wheel_items_for_category(category, detected);
        self.wheel.set_wheel_items(category, items);
        let first_name = paths
            .first()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str());
        self.wheel.set_selection_context(first_name, paths.len());

        self.wheel.open(entropy_core::config::WheelMode::Hold);
        self.window.set_visible(true);

        self.reposition_x11(root_x, root_y);
    }

    /// Display an empty wheel after the raw XDND target has been mapped.
    ///
    /// Actions remain absent until a strictly validated URI selection arrives.
    pub fn begin_drag_at(&self, root_x: i32, root_y: i32, category: WheelCategory) {
        self.drag_active.set(true);
        self.paths_ready.set(false);
        self.anchor.set((root_x, root_y));
        self.selected_paths.borrow_mut().clear();
        self.detected_files.borrow_mut().clear();
        self.current_category.set(category);
        self.wheel.set_wheel_items(category, Vec::new());
        self.wheel.set_selection_context(None, 0);
        self.wheel.open(entropy_core::config::WheelMode::Hold);
        self.window.set_visible(true);
        self.reposition_x11(root_x, root_y);
    }

    /// Populate a drag wheel only after the worker validates the complete payload.
    pub fn set_drag_paths(
        &self,
        paths: Vec<PathBuf>,
        detected: Vec<entropy_core::detection::DetectedFile>,
    ) {
        if !self.drag_active.get() {
            return;
        }
        let category = self.current_category.get();
        self.selected_paths.replace(paths.clone());
        self.detected_files.replace(detected.clone());
        self.paths_ready.set(true);
        self.wheel
            .set_wheel_items(category, wheel_items_for_category(category, &detected));
        let first_name = paths
            .first()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str());
        self.wheel.set_selection_context(first_name, paths.len());
    }

    /// Update highlighted wedge from current root coordinates.
    pub fn update_root_pointer(&self, root_x: i32, root_y: i32) {
        let (ax, ay) = self.anchor.get();
        let (rel_x, rel_y) = wheel_local_point(
            crate::desktop_trigger::state_machine::Point::new(ax, ay),
            crate::desktop_trigger::state_machine::Point::new(root_x, root_y),
            self.wheel_size as u32,
        );
        self.wheel.update_drag_hover(rel_x, rel_y);
    }

    /// Switch category while shown.
    pub fn switch_category(&self, category: WheelCategory) {
        if category == self.current_category.get() {
            return;
        }
        self.current_category.set(category);
        let items = if self.paths_ready.get() {
            wheel_items_for_category(category, &self.detected_files.borrow())
        } else {
            Vec::new()
        };
        self.wheel.set_wheel_items(category, items);
    }

    /// Release modifier over wedge to execute, or cancel if center/outside.
    pub fn release(&self, root_x: i32, root_y: i32) -> Option<WheelAction> {
        let (ax, ay) = self.anchor.get();
        let half = (self.wheel_size as f64) / 2.0;
        let rel_x = half + (root_x - ax) as f64;
        let rel_y = half + (root_y - ay) as f64;
        let action = self.wheel.get_action_at(rel_x, rel_y);
        if let Some(action) = action {
            self.finish_gesture_for_action(&action);
            self.execute(action);
            Some(action)
        } else {
            self.hide();
            None
        }
    }

    /// Execute dropped paths at given release point.
    pub fn drop_paths(&self, root_x: i32, root_y: i32, paths: Vec<PathBuf>) {
        if !self.drag_active.get() || !self.paths_ready.get() {
            self.hide();
            return;
        }
        let Ok(paths) = validate_local_paths(&paths) else {
            self.hide();
            return;
        };
        if paths != *self.selected_paths.borrow() {
            self.hide();
            return;
        }
        let (ax, ay) = self.anchor.get();
        let (rel_x, rel_y) = wheel_local_point(
            crate::desktop_trigger::state_machine::Point::new(ax, ay),
            crate::desktop_trigger::state_machine::Point::new(root_x, root_y),
            self.wheel_size as u32,
        );
        let action = self.wheel.get_action_at(rel_x, rel_y);
        if let Some(action) = action {
            self.finish_gesture_for_action(&action);
            self.execute(action);
        } else {
            self.hide();
        }
    }

    fn finish_gesture_for_action(&self, action: &WheelAction) {
        self.drag_active.set(false);
        self.paths_ready.set(false);
        self.wheel.close();
        if crate::app::wheel_action_requires_dialog(action) {
            self.window.set_focusable(true);
        } else {
            self.window.set_visible(false);
        }
    }

    /// Cancel and hide the overlay.
    pub fn cancel(&self) {
        self.hide();
    }

    /// Hide window and reset wheel state.
    pub fn hide(&self) {
        self.drag_active.set(false);
        self.paths_ready.set(false);
        self.wheel.close();
        self.window.set_visible(false);
    }

    #[allow(dead_code)]
    pub fn is_visible(&self) -> bool {
        self.window.is_visible()
    }

    fn execute(&self, action: WheelAction) {
        let paths = self.selected_paths.borrow().clone();
        let detected = self.detected_files.borrow().clone();
        let mut drag_settings = self.settings.borrow().clone();
        drag_settings.collision_policy = ConfigCollisionPolicy::Rename;
        let drag_settings = Rc::new(RefCell::new(drag_settings));
        execute_wheel_action(
            action,
            &paths,
            Some(&detected),
            Some(&self.window),
            &self.status,
            &self.selection,
            self.processing.as_ref(),
            &self.poll_active,
            &self.notifications,
            &drag_settings,
        );
    }

    pub fn update_visual_settings(&self, new_settings: &Settings) {
        self.wheel.set_visual_options(
            new_settings.wheel_size,
            new_settings.wheel_opacity,
            new_settings.animations_enabled,
            &new_settings.accent_color,
        );
    }

    pub fn status(&self) -> StatusModel {
        self.status.clone()
    }

    pub fn processing(&self) -> Option<Rc<ProcessingService>> {
        self.processing.clone()
    }

    fn reposition_x11(&self, root_x: i32, root_y: i32) {
        let half = self.wheel_size / 2;
        let x = root_x - half;
        let y = root_y - half;
        let size = self.wheel_size as u32;

        let mut client_opt = self.x11_client.borrow_mut();
        if client_opt.is_none() {
            *client_opt = crate::desktop_trigger::x11::X11Client::connect().ok();
        }
        if let Some(client) = client_opt.as_ref()
            && let Ok(Some(xid)) = client
                .find_window_by_pid_and_title(Some(std::process::id()), "Entropy Radial Overlay")
        {
            let _ = client.configure_overlay_window_properties(xid);
            let _ = client.configure_window_position_and_size(xid, x, y, size, size);
        }

        glib::timeout_add_local_once(Duration::from_millis(1), move || {
            let Ok(client) = crate::desktop_trigger::x11::X11Client::connect() else {
                return;
            };
            let Ok(Some(xid)) = client
                .find_window_by_pid_and_title(Some(std::process::id()), "Entropy Radial Overlay")
            else {
                return;
            };
            let _ = client.configure_overlay_window_properties(xid);
            let _ = client.configure_window_position_and_size(xid, x, y, size, size);
            eprintln!("[drag] visual-mapped anchor={root_x},{root_y}");
        });
    }
}

/// Build and display the dedicated radial overlay window (for standalone ServiceMenu invocation).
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
    {
        let current = settings.borrow();
        wheel.set_visual_options(
            current.wheel_size,
            current.wheel_opacity,
            current.animations_enabled,
            &current.accent_color,
        );
    }
    let first_name = paths
        .first()
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str());
    wheel.set_selection_context(first_name, paths.len());
    let current_category = Rc::new(Cell::new(initial_category));

    let items = wheel_items_for_category(initial_category, &detected);
    wheel.set_wheel_items(initial_category, items);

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

        execute_wheel_action(
            action,
            &paths_clone,
            None,
            Some(&action_parent),
            &status_clone,
            &selection_clone,
            proc_clone.as_ref(),
            &poll_clone,
            &notif_clone,
            &sett_clone,
        );
    });

    let win_cancel = window.downgrade();
    wheel.connect_cancel(move || {
        if let Some(win) = win_cancel.upgrade() {
            win.close();
        }
    });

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
