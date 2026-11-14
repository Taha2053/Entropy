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
use crate::desktop_trigger::state_machine::Point;
use crate::desktop_trigger::trigger::{overlay_physical_geometry, root_to_widget_local};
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
    /// Physical root origin last requested for the daemon window; used when the
    /// actual origin cannot be queried.
    placed_origin: Cell<(i32, i32)>,
    overlay_xid: Rc<Cell<Option<u32>>>,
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
            placed_origin: Cell::new((0, 0)),
            overlay_xid: Rc::new(Cell::new(None)),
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
        let items = self.items_for(category, detected);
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

    /// Arm a drag gesture after the raw XDND target has been mapped.
    ///
    /// Nothing is shown here: the wheel stays unmapped until a strictly
    /// validated, fully detected URI selection yields actions (`set_drag_paths`).
    pub fn begin_drag_at(&self, root_x: i32, root_y: i32, category: WheelCategory) {
        self.drag_active.set(true);
        self.paths_ready.set(false);
        self.anchor.set((root_x, root_y));
        self.window.set_focusable(false);
        self.window.set_visible(false);
        self.pointer.set((root_x, root_y));
        self.selected_paths.borrow_mut().clear();
        self.detected_files.borrow_mut().clear();
        self.current_category.set(category);
        self.wheel.set_wheel_items(category, Vec::new());
        self.wheel.set_selection_context(None, 0, None);
    }

    /// Populate and reveal a drag wheel only after the complete payload is
    /// revalidated, every path is detected, and the category has actions.
    /// Anything less keeps the overlay hidden (fail closed).
    pub fn set_drag_paths(
        &self,
        paths: Vec<PathBuf>,
        detected: Vec<entropy_core::detection::DetectedFile>,
    ) {
        if !self.drag_active.get() {
            return;
        }
        let complete = validate_local_paths(&paths)
            .is_ok_and(|valid| valid == paths && detected.len() == paths.len());
        if !complete {
            self.paths_ready.set(false);
            self.selected_paths.borrow_mut().clear();
            self.detected_files.borrow_mut().clear();
            self.wheel
                .set_wheel_items(self.current_category.get(), Vec::new());
            self.wheel.set_selection_context(None, 0, None);
            self.sync_drag_visibility();
            return;
        }
        let category = self.current_category.get();
        self.selected_paths.replace(paths.clone());
        self.detected_files.replace(detected.clone());
        self.paths_ready.set(true);
        self.wheel
            .set_wheel_items(category, self.items_for(category, &detected));
        let first_name = paths
            .first()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str());
        let size_str = compute_total_size(&paths);
        self.wheel
            .set_selection_context(first_name, paths.len(), size_str.as_deref());
        self.sync_drag_visibility();
    }

    /// Map the drag wheel only while a validated selection has actions in the
    /// current category; otherwise keep every overlay surface hidden.
    fn sync_drag_visibility(&self) {
        let has_actions = self.paths_ready.get()
            && !self
                .items_for(self.current_category.get(), &self.detected_files.borrow())
                .is_empty();
        if has_actions {
            if !self.window.is_visible() {
                let (x, y) = self.anchor.get();
                self.wheel.open(entropy_core::config::WheelMode::Hold);
                self.window.set_visible(true);
                self.reposition_x11(x, y);
            }
        } else if self.window.is_visible() {
            self.wheel.close();
            self.window.set_visible(false);
        }
    }

    /// Wheel items for `files`, minus actions the user hid in settings.
    fn items_for(
        &self,
        category: WheelCategory,
        files: &[entropy_core::detection::DetectedFile],
    ) -> Vec<entropy_core::capabilities::WheelItem> {
        wheel_items_for_category(
            category,
            files,
            &self.settings.borrow().hidden_wheel_actions,
        )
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
            self.items_for(category, &self.detected_files.borrow())
        } else {
            Vec::new()
        };
        self.wheel.set_wheel_items(category, items);
        if self.drag_active.get() {
            self.sync_drag_visibility();
        }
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

    /// Wheel widget's logical offset inside the X11 window (surface transform plus
    /// container layout); zero before the first allocation.
    fn widget_offset(&self) -> (f64, f64) {
        let (sx, sy) = self.window.surface_transform();
        let p = self
            .wheel
            .widget()
            .compute_point(&self.window, &gtk::graphene::Point::new(0.0, 0.0))
            .map_or((0.0, 0.0), |p| (f64::from(p.x()), f64::from(p.y())));
        (sx + p.0, sy + p.1)
    }

    /// Map a physical X11 root point to logical wheel-widget coordinates using the
    /// window's actual root origin and GDK scale.
    fn local_point(&self, root_x: i32, root_y: i32) -> (f64, f64) {
        let actual = self.x11_client.borrow().as_ref().and_then(|client| {
            let xid = self.overlay_xid.get()?;
            client.window_root_origin(xid).ok()
        });
        let origin = actual.unwrap_or_else(|| {
            let (x, y) = self.placed_origin.get();
            Point::new(x, y)
        });
        root_to_widget_local(
            Point::new(root_x, root_y),
            origin,
            self.window.scale_factor(),
            self.widget_offset(),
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
        let (ox, oy) = self.widget_offset();
        let center = (
            ox + f64::from(w) / 2.0,
            oy + crate::wheel::WHEEL_TOP_PADDING + f64::from(w) / 2.0,
        );
        let (x, y, size_w, size_h) = overlay_physical_geometry(
            Point::new(root_x, root_y),
            (w, h),
            center,
            self.window.scale_factor(),
        );
        self.placed_origin.set((x, y));
        let mut client_opt = self.x11_client.borrow_mut();
        if client_opt.is_none() {
            *client_opt = crate::desktop_trigger::x11::X11Client::connect().ok();
        }
        if let Some(client) = client_opt.as_ref()
            && let Ok(Some(xid)) =
                client.find_window_by_pid_and_title(Some(std::process::id()), DAEMON_OVERLAY_TITLE)
        {
            self.overlay_xid.set(Some(xid));
            let _ = client.configure_overlay_window_properties(xid);
            let _ = client.configure_window_position_and_size(xid, x, y, size_w, size_h);
        }

        let overlay_xid = self.overlay_xid.clone();
        glib::timeout_add_local_once(Duration::from_millis(1), move || {
            let Ok(client) = crate::desktop_trigger::x11::X11Client::connect() else {
                return;
            };
            let Ok(Some(xid)) =
                client.find_window_by_pid_and_title(Some(std::process::id()), DAEMON_OVERLAY_TITLE)
            else {
                return;
            };
            overlay_xid.set(Some(xid));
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
    let anchor = Point::new(i32::from(pointer.root_x), i32::from(pointer.root_y));
    window.connect_map(move |window| {
        let Ok(windows) = client.find_windows_by_pid_and_title(pid, TITLE) else {
            return;
        };
        let center = (
            f64::from(w) / 2.0,
            crate::wheel::WHEEL_TOP_PADDING + f64::from(w) / 2.0,
        );
        let (x, y, pw, ph) =
            overlay_physical_geometry(anchor, (w, h), center, window.scale_factor());
        if let Some(xid) = windows.into_iter().find(|xid| !existing.contains(xid)) {
            let _ = client.configure_window_position_and_size(xid, x, y, pw, ph);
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

    let items = wheel_items_for_category(
        initial_category,
        &detected,
        &settings.borrow().hidden_wheel_actions,
    );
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
        let hidden_clone = settings.borrow().hidden_wheel_actions.clone();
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
                let items = wheel_items_for_category(cat, &det_clone, &hidden_clone);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Isolated-X11 smoke: run under Xvfb with `GDK_BACKEND=x11` and `GDK_SCALE=1`
    /// or `2`: `cargo test -p entropy-app overlay::tests -- --ignored`.
    #[test]
    #[ignore = "requires an isolated X11 display (Xvfb)"]
    fn daemon_overlay_maps_physical_anchor_to_logical_wheel_center() {
        adw::init().expect("GTK/X11 display");
        let app = adw::Application::new(
            Some("dev.entropy.OverlaySmoke"),
            gtk::gio::ApplicationFlags::NON_UNIQUE,
        );
        app.register(None::<&gtk::gio::Cancellable>)
            .expect("register");
        let settings = Rc::new(RefCell::new(Settings::default()));
        let size = settings.borrow().wheel_size as f64;
        let session = OverlaySession::new(
            &app,
            settings,
            None,
            Rc::new(Cell::new(false)),
            NotificationController::new(&app, false),
        );
        let anchor = (900, 700);
        session.show_at(anchor.0, anchor.1, WheelCategory::Conversion, &[], &[]);

        let ctx = glib::MainContext::default();
        let settle = |ms| {
            let deadline = std::time::Instant::now() + Duration::from_millis(ms);
            while std::time::Instant::now() < deadline {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        settle(2000);
        // Re-place after allocation so widget offsets are real, then settle.
        session.reposition_x11(anchor.0, anchor.1);
        settle(500);

        let scale = session.window.scale_factor();
        let xid = session.overlay_xid.get().expect("overlay window mapped");
        let client = crate::desktop_trigger::x11::X11Client::connect().expect("x11");
        let origin = client.window_root_origin(xid).expect("origin");
        let (ox, oy) = session.widget_offset();
        let center = (size / 2.0, crate::wheel::WHEEL_TOP_PADDING + size / 2.0);
        assert_eq!(
            (
                f64::from(anchor.0 - origin.x),
                f64::from(anchor.1 - origin.y)
            ),
            (
                (ox + center.0) * f64::from(scale),
                (oy + center.1) * f64::from(scale)
            ),
            "window placed in physical pixels at scale {scale}"
        );
        let (lx, ly) = session.local_point(anchor.0, anchor.1);
        assert!(
            (lx - center.0).abs() < 0.5 && (ly - center.1).abs() < 0.5,
            "{lx},{ly}"
        );
        let (rx, _) = session.local_point(anchor.0 + 100 * scale, anchor.1);
        assert!((rx - (center.0 + 100.0)).abs() < 0.5, "{rx}");
    }
}

#[cfg(test)]
mod drag_visibility_tests {
    use super::*;

    /// Run under Xvfb with `GDK_BACKEND=x11`:
    /// `cargo test -p entropy-app overlay::drag_visibility_tests -- --ignored`.
    #[test]
    #[ignore = "requires an isolated X11 display (Xvfb)"]
    fn drag_overlay_hidden_until_validated_selection_has_actions() {
        adw::init().expect("GTK/X11 display");
        let app = adw::Application::new(
            Some("dev.entropy.OverlayDragGate"),
            gtk::gio::ApplicationFlags::NON_UNIQUE,
        );
        app.register(None::<&gtk::gio::Cancellable>)
            .expect("register");
        let session = OverlaySession::new(
            &app,
            Rc::new(RefCell::new(Settings::default())),
            None,
            Rc::new(Cell::new(false)),
            NotificationController::new(&app, false),
        );
        let ctx = glib::MainContext::default();
        let settle = || {
            for _ in 0..20 {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let png = dir.path().join("a.txt");
        std::fs::write(&png, b"hello entropy\n").expect("write file");
        let missing = dir.path().join("missing.txt");
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&png, &link).expect("symlink");

        // Armed but no payload yet: nothing visible (no chips, no empty wheel).
        session.begin_drag_at(500, 400, WheelCategory::FileActions);
        settle();
        assert!(!session.window.is_visible(), "visible before paths");
        assert!(!session.drag_action_ready());

        // Mixed valid + missing/symlink payloads fail closed and stay hidden.
        for bad in [
            vec![png.clone(), missing.clone()],
            vec![png.clone(), link.clone()],
        ] {
            let detected = crate::app::detect_files_helper(&bad);
            session.set_drag_paths(bad, detected);
            settle();
            assert!(!session.window.is_visible(), "visible for invalid payload");
            assert!(!session.drag_action_ready());
        }

        // A complete, validated, detected selection reveals the wheel.
        let good = vec![png.clone()];
        let detected = crate::app::detect_files_helper(&good);
        assert_eq!(detected.len(), 1);
        session.set_drag_paths(good, detected);
        settle();
        assert!(session.window.is_visible(), "valid selection not shown");

        // Cancellation hides it again.
        session.cancel();
        settle();
        assert!(!session.window.is_visible());
    }
}
