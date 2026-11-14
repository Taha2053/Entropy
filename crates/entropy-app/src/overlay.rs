// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dedicated frameless radial wheel overlay window for desktop file-manager integration.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use entropy_core::capabilities::{WheelAction, WheelCategory, wheel_items_for_category};
use entropy_core::config::{CollisionPolicy as ConfigCollisionPolicy, Settings};
use gtk::{gdk, glib};

use crate::app::{StatusModel, detect_files_helper, execute_wheel_action};
use crate::desktop_trigger::trigger::wheel_local_point_with_offset;
use crate::desktop_trigger::xdnd::validate_local_paths;
use crate::platform::NotificationController;
use crate::processing::ProcessingService;
use crate::wheel::RadialWheel;

/// Reusable non-focus-stealing radial wheel session controlled by pointer polling or drag.
pub struct OverlaySession {
    window: adw::ApplicationWindow,
    wheel: Rc<RadialWheel>,
    current_category: Cell<WheelCategory>,
    detected_files: RefCell<Vec<entropy_core::detection::DetectedFile>>,
    selected_paths: RefCell<Vec<PathBuf>>,
    anchor: Cell<(i32, i32)>,
    pointer: Cell<(i32, i32)>,
    drag_active: Cell<bool>,
    paths_ready: Cell<bool>,
    wheel_size: Cell<i32>,
    status: StatusModel,
    processing: Option<Rc<ProcessingService>>,
    poll_active: Rc<Cell<bool>>,
    notifications: NotificationController,
    settings: Rc<RefCell<Settings>>,
    x11_client: RefCell<Option<crate::desktop_trigger::x11::X11Client>>,
}
fn compute_total_size(paths: &[PathBuf]) -> Option<String> {
    let sum: u64 = paths
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
        .sum();
    if sum > 0 {
        Some(crate::wheel::format_file_size(sum))
    } else {
        None
    }
}

/// Title of standalone (`--overlay`) wheel windows.
pub const OVERLAY_TITLE: &str = "Entropy Radial Overlay";
/// Title unique to the daemon's single overlay surface, so X11 repositioning
/// resolves exactly that window and never a concurrently open standalone wheel.
pub const DAEMON_OVERLAY_TITLE: &str = "Entropy Radial Overlay (desktop)";

/// Whether `window` is any radial overlay surface (daemon or standalone).
pub fn is_overlay_window(window: &impl IsA<gtk::Window>) -> bool {
    window
        .as_ref()
        .title()
        .is_some_and(|title| title.starts_with(OVERLAY_TITLE))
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
        let w = wheel_size;
        let h = wheel_size + crate::wheel::WHEEL_EXTRA_HEIGHT as i32;
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(DAEMON_OVERLAY_TITLE)
            .default_width(w)
            .default_height(h)
            .resizable(false)
            .decorated(false)
            .hide_on_close(true)
            .can_focus(false)
            .focusable(false)
            .focus_on_click(false)
            .css_classes(["entropy-overlay-window"])
            .build();

        let status = StatusModel::new();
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
        wheel_widget.set_size_request(w, h);
        container.append(wheel_widget);

        window.set_content(Some(&container));

        let x11_client = crate::desktop_trigger::x11::X11Client::connect().ok();

        Rc::new(Self {
            window,
            wheel,
            current_category: Cell::new(WheelCategory::Conversion),
            detected_files: RefCell::new(Vec::new()),
            selected_paths: RefCell::new(Vec::new()),
            anchor: Cell::new((0, 0)),
            wheel_size: Cell::new(wheel_size),
            pointer: Cell::new((0, 0)),
            status,
            drag_active: Cell::new(false),
            paths_ready: Cell::new(false),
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
        self.window.set_focusable(false);
        self.pointer.set((root_x, root_y));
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
        let size_str = compute_total_size(paths);
        self.wheel
            .set_selection_context(first_name, paths.len(), size_str.as_deref());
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
        self.window.set_focusable(false);
        self.pointer.set((root_x, root_y));
        self.selected_paths.borrow_mut().clear();
        self.detected_files.borrow_mut().clear();
        self.current_category.set(category);
        self.wheel.set_wheel_items(category, Vec::new());
        self.wheel.set_selection_context(None, 0, None);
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
        let size_str = compute_total_size(&paths);
        self.wheel
            .set_selection_context(first_name, paths.len(), size_str.as_deref());
    }

    /// Update highlighted wedge from current root coordinates.
    pub fn update_root_pointer(&self, root_x: i32, root_y: i32) {
        self.pointer.set((root_x, root_y));
        let (rel_x, rel_y) = self.local_point(root_x, root_y);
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
        let (rel_x, rel_y) = self.local_point(root_x, root_y);
        let action = self.wheel.get_action_at(rel_x, rel_y);
        if let Some(action) = action {
            self.finish_gesture_for_action(&action);
            if self.execute(action) {
                Some(action)
            } else {
                self.hide();
                None
            }
        } else {
            self.hide();
            None
        }
    }

    /// Execute dropped paths at given release point.
    pub fn drop_paths(&self, root_x: i32, root_y: i32, paths: Vec<PathBuf>) -> bool {
        if !self.drag_active.get() || !self.paths_ready.get() {
            self.hide();
            return false;
        }
        let Ok(paths) = validate_local_paths(&paths) else {
            self.hide();
            return false;
        };
        if paths != *self.selected_paths.borrow() {
            self.hide();
            return false;
        }
        let (rel_x, rel_y) = self.local_point(root_x, root_y);
        let action = self.wheel.get_action_at(rel_x, rel_y);
        if let Some(action) = action {
            self.finish_gesture_for_action(&action);
            let accepted = self.execute(action);
            if !accepted {
                self.hide();
            }
            accepted
        } else {
            self.hide();
            false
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
        self.window.set_focusable(false);
        self.window.set_visible(false);
    }

    fn execute(&self, action: WheelAction) -> bool {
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
            self.processing.as_ref(),
            &self.poll_active,
            &self.notifications,
            &drag_settings,
        )
    }

    pub fn update_visual_settings(&self, new_settings: &Settings) {
        self.wheel_size.set(new_settings.wheel_size as i32);
        self.window.set_default_size(
            self.wheel_size.get(),
            self.wheel_size.get() + crate::wheel::WHEEL_EXTRA_HEIGHT as i32,
        );
        self.wheel.widget().set_size_request(
            self.wheel_size.get(),
            self.wheel_size.get() + crate::wheel::WHEEL_EXTRA_HEIGHT as i32,
        );
        self.wheel.set_visual_options(
            new_settings.wheel_size,
            new_settings.wheel_opacity,
            new_settings.animations_enabled,
            &new_settings.accent_color,
        );
        if self.window.is_visible() {
            let (x, y) = self.anchor.get();
            self.reposition_x11(x, y);
            let (x, y) = self.pointer.get();
            self.update_root_pointer(x, y);
        }
    }

    pub fn set_notifications_enabled(&self, enabled: bool) {
        self.notifications.set_enabled(enabled);
    }

    pub fn status(&self) -> StatusModel {
        self.status.clone()
    }

    pub fn processing(&self) -> Option<Rc<ProcessingService>> {
        self.processing.clone()
    }

    fn local_point(&self, root_x: i32, root_y: i32) -> (f64, f64) {
        let (ax, ay) = self.anchor.get();
        wheel_local_point_with_offset(
            crate::desktop_trigger::state_machine::Point::new(ax, ay),
            crate::desktop_trigger::state_machine::Point::new(root_x, root_y),
            self.wheel_size.get() as u32,
            crate::wheel::WHEEL_TOP_PADDING,
        )
    }

    pub fn drag_action_ready(&self) -> bool {
        if !self.drag_active.get() || !self.paths_ready.get() {
            return false;
        }
        let (x, y) = self.pointer.get();
        let (x, y) = self.local_point(x, y);
        self.wheel.get_action_at(x, y).is_some()
    }

    fn reposition_x11(&self, root_x: i32, root_y: i32) {
        let w = self.wheel_size.get();
        let h = w + crate::wheel::WHEEL_EXTRA_HEIGHT as i32;
        let cx = w / 2;
        let cy = crate::wheel::WHEEL_TOP_PADDING as i32 + w / 2;
        let x = root_x - cx;
        let y = root_y - cy;
        let size_w = w as u32;
        let size_h = h as u32;

        let mut client_opt = self.x11_client.borrow_mut();
        if client_opt.is_none() {
            *client_opt = crate::desktop_trigger::x11::X11Client::connect().ok();
        }
        if let Some(client) = client_opt.as_ref()
            && let Ok(Some(xid)) =
                client.find_window_by_pid_and_title(Some(std::process::id()), DAEMON_OVERLAY_TITLE)
        {
            let _ = client.configure_overlay_window_properties(xid);
            let _ = client.configure_window_position_and_size(xid, x, y, size_w, size_h);
        }

        glib::timeout_add_local_once(Duration::from_millis(1), move || {
            let Ok(client) = crate::desktop_trigger::x11::X11Client::connect() else {
                return;
            };
            let Ok(Some(xid)) =
                client.find_window_by_pid_and_title(Some(std::process::id()), DAEMON_OVERLAY_TITLE)
            else {
                return;
            };
            let _ = client.configure_overlay_window_properties(xid);
            let _ = client.configure_window_position_and_size(xid, x, y, size_w, size_h);
            eprintln!("[drag] visual-mapped anchor={root_x},{root_y}");
        });
    }
}

/// Centers the standalone wheel on the root pointer once its X11 window maps.
///
/// Windows already carrying the shared overlay title (the daemon session) are
/// excluded so only the newly mapped standalone window is moved.
fn center_standalone_overlay_on_pointer(window: &adw::ApplicationWindow, w: i32, h: i32) {
    const TITLE: &str = OVERLAY_TITLE;
    let Ok(client) = crate::desktop_trigger::x11::X11Client::connect() else {
        return;
    };
    let pid = std::process::id();
    let existing = client
        .find_windows_by_pid_and_title(pid, TITLE)
        .unwrap_or_default();
    let Ok(pointer) = client.poll_snapshot() else {
        return;
    };
    let x = i32::from(pointer.root_x) - w / 2;
    let y = i32::from(pointer.root_y) - (crate::wheel::WHEEL_TOP_PADDING as i32 + w / 2);
    window.connect_map(move |_| {
        let Ok(windows) = client.find_windows_by_pid_and_title(pid, TITLE) else {
            return;
        };
        if let Some(xid) = windows.into_iter().find(|xid| !existing.contains(xid)) {
            let _ = client.configure_window_position_and_size(xid, x, y, w as u32, h as u32);
        }
    });
}

/// Build and display the dedicated radial overlay window (for standalone ServiceMenu invocation).
pub fn build_overlay_window(
    app: &adw::Application,
    initial_category: WheelCategory,
    paths: &[PathBuf],
) {
    let daemon = crate::app::daemon_overlay(app);
    let settings = daemon.settings.clone();
    let status = daemon.status();
    let detected = detect_files_helper(paths);
    if detected.len() != paths.len() || paths.is_empty() {
        status
            .set_fatal("The complete file selection is no longer readable; select the files again");
        let dialog = adw::AlertDialog::builder()
            .heading("Cannot open selection")
            .body("One or more selected files could not be read. Select the files again.")
            .build();
        dialog.add_response("close", "Close");
        dialog.present(None::<&gtk::Window>);
        return;
    }
    let processing = daemon.processing();
    let processing_poll_active = daemon.poll_active.clone();
    let notifications = daemon.notifications.clone();

    let wheel_size = settings.borrow().wheel_size as i32;
    let w = wheel_size;
    let h = wheel_size + crate::wheel::WHEEL_EXTRA_HEIGHT as i32;
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(OVERLAY_TITLE)
        .default_width(w)
        .default_height(h)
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
    let size_str = compute_total_size(paths);
    wheel.set_selection_context(first_name, paths.len(), size_str.as_deref());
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
    wheel_widget.set_size_request(w, h);
    container.append(wheel_widget);

    window.set_content(Some(&container));

    let paths_clone = paths.to_vec();
    let status_clone = status.clone();
    let proc_clone = processing.clone();
    let poll_clone = processing_poll_active.clone();
    let notif_clone = notifications.clone();
    let sett_clone = settings.clone();
    let action_parent = window.downgrade();
    let activated = Rc::new(Cell::new(false));
    let action_activated = activated.clone();

    wheel.connect_action_activate(move |action| {
        if action_activated.replace(true) {
            return;
        }
        let Some(action_parent) = action_parent.upgrade() else {
            return;
        };

        let requires_dialog = crate::app::wheel_action_requires_dialog(&action);
        let accepted = execute_wheel_action(
            action,
            &paths_clone,
            None,
            Some(&action_parent),
            &status_clone,
            proc_clone.as_ref(),
            &poll_clone,
            &notif_clone,
            &sett_clone,
        );
        if !requires_dialog || !accepted {
            action_parent.close();
        }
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
    let action_started = activated.clone();
    window.connect_is_active_notify(move |win| {
        if win.is_active() {
            was_active_c.set(true);
        } else if was_active_c.get()
            && !action_started.get()
            && let Some(w) = win_deact.upgrade()
        {
            w.close();
        }
    });

    center_standalone_overlay_on_pointer(&window, w, h);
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
