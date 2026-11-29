// SPDX-License-Identifier: AGPL-3.0-or-later
//! Dedicated frameless radial wheel overlay window for desktop file-manager integration.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use entropy_core::capabilities::{
    WheelAction, WheelCategory, selection_formats_compatible, wheel_items_for_category,
};
use entropy_core::config::{CollisionPolicy as ConfigCollisionPolicy, Settings};
use gtk::{gdk, glib};

use crate::app::{StatusModel, detect_files_helper, execute_wheel_action};
use crate::desktop_trigger::paths::validate_local_paths;
use crate::desktop_trigger::window::{self, OverlayWindow};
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
    native: OverlayWindow,
    /// Physical screen origin last requested for the daemon window; used when the
    /// actual origin cannot be queried.
    placed_origin: Cell<(i32, i32)>,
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

        let native = OverlayWindow::new(&window);

        let session = Rc::new(Self {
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
            native,
            placed_origin: Cell::new((0, 0)),
        });
        #[cfg(windows)]
        session.install_drop_target();
        session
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
        // A mixed-format selection gets no wheel in any category.
        if !selection_formats_compatible(detected) {
            self.hide();
            return;
        }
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

        self.reposition(root_x, root_y);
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
                self.reposition(x, y);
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

    /// Hide only if the drag armed by `begin_drag_at` is still pending (no
    /// payload was ever accepted or executed); anything else is left untouched.
    // Used by the Windows drag trigger; the Linux XDND path never leaves a pending drag.
    #[cfg_attr(unix, allow(dead_code))]
    pub fn cancel_pending_drag(&self) {
        if self.drag_active.get() {
            self.hide();
        }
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
            self.reposition(x, y);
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

    /// Wheel widget's logical offset inside the native window (surface transform plus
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

    /// Map a physical screen point to logical wheel-widget coordinates using the
    /// window's actual screen origin and surface scale.
    fn local_point(&self, root_x: i32, root_y: i32) -> (f64, f64) {
        let origin = self
            .native
            .origin()
            .unwrap_or_else(|| self.placed_origin.get());
        window::root_to_local(&self.window, (root_x, root_y), origin, self.widget_offset())
    }

    #[cfg(unix)]
    pub fn drag_action_ready(&self) -> bool {
        if !self.drag_active.get() || !self.paths_ready.get() {
            return false;
        }
        let (x, y) = self.pointer.get();
        let (x, y) = self.local_point(x, y);
        self.wheel.get_action_at(x, y).is_some()
    }

    fn reposition(&self, root_x: i32, root_y: i32) {
        let w = self.wheel_size.get();
        let h = w + crate::wheel::WHEEL_EXTRA_HEIGHT as i32;
        let (ox, oy) = self.widget_offset();
        let center = (
            ox + f64::from(w) / 2.0,
            oy + crate::wheel::WHEEL_TOP_PADDING + f64::from(w) / 2.0,
        );
        let geometry = window::overlay_geometry(&self.window, (root_x, root_y), (w, h), center);
        self.placed_origin.set((geometry.0, geometry.1));
        self.native
            .place(DAEMON_OVERLAY_TITLE, geometry, (root_x, root_y));
    }

    /// Windows has no raw XDND destination: the armed drag wheel itself is the
    /// drop destination. Copy-only `FileList` payloads are revalidated as one
    /// transaction and dispatched at the pointer's physical screen position.
    #[cfg(windows)]
    fn install_drop_target(self: &Rc<Self>) {
        let target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let session = Rc::downgrade(self);
        target.connect_drop(move |_, value, _, _| {
            let Some(session) = session.upgrade() else {
                return false;
            };
            let Ok(list) = value.get::<gdk::FileList>() else {
                session.hide();
                return false;
            };
            let Some(paths) = list
                .files()
                .iter()
                .map(|file| file.path())
                .collect::<Option<Vec<_>>>()
            else {
                session.hide();
                return false;
            };
            let Ok(paths) = validate_local_paths(&paths) else {
                session.hide();
                return false;
            };
            let Some((root_x, root_y)) = window::pointer_position() else {
                session.hide();
                return false;
            };
            session.drop_paths(root_x, root_y, paths)
        });
        self.window.add_controller(target);
    }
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
    if !selection_formats_compatible(&detected) {
        status.set_fatal("The selected files are in different formats; select files of one format");
        let dialog = adw::AlertDialog::builder()
            .heading("Cannot open selection")
            .body("The selected files are in different formats. Select files of one format.")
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

    window::center_standalone_on_pointer(
        &window,
        OVERLAY_TITLE,
        (w, h),
        (
            f64::from(w) / 2.0,
            crate::wheel::WHEEL_TOP_PADDING + f64::from(w) / 2.0,
        ),
    );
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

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
        session.reposition(anchor.0, anchor.1);
        settle(500);

        let scale = session.window.scale_factor();
        let xid = session.native.xid().expect("overlay window mapped");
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

#[cfg(all(test, unix))]
mod drag_visibility_tests {
    use super::*;
    use std::time::Duration;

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

#[cfg(all(test, unix))]
mod float_shelf_tests {
    use super::*;
    use crate::desktop_trigger::x11::X11Client;
    use entropy_core::capabilities::FileManagementAction;
    use std::time::Duration;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

    fn settle(ms: u64) {
        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < deadline {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn warp_pointer(client: &X11Client, (x, y): (i32, i32)) {
        let connection = client.connection();
        let root = connection.setup().roots[client.screen_num()].root;
        connection
            .warp_pointer(x11rb::NONE, root, 0, 0, 0, 0, x as i16, y as i16)
            .expect("warp pointer")
            .check()
            .expect("pointer warped");
        connection.flush().expect("flush");
    }

    /// Centre of the visible shelf in physical root pixels, from the X server.
    fn shelf_center(client: &X11Client) -> (i32, i32) {
        let shelf = crate::floating_shelf::window().expect("shelf was created");
        assert!(shelf.is_mapped(), "shelf window is not mapped");
        let xid = client
            .find_window_by_pid_and_title(Some(std::process::id()), "Entropy Shelf")
            .expect("query windows")
            .expect("shelf is a top-level X11 window");
        let origin = client.window_root_origin(xid).expect("shelf origin");
        let scale = shelf.scale_factor().max(1);
        let (shadow_x, shadow_y) = shelf.surface_transform();
        (
            origin.x + (shadow_x * f64::from(scale)).round() as i32 + shelf.width() * scale / 2,
            origin.y + (shadow_y * f64::from(scale)).round() as i32 + shelf.height() * scale / 2,
        )
    }

    fn assert_shelf_at(client: &X11Client, pointer: (i32, i32), trigger: &str) {
        let center = shelf_center(client);
        assert!(
            (center.0 - pointer.0).abs() <= 2 && (center.1 - pointer.1).abs() <= 2,
            "{trigger}: shelf centred at {center:?}, expected near the pointer {pointer:?}"
        );
        let xid = client
            .find_window_by_pid_and_title(Some(std::process::id()), "Entropy Shelf")
            .unwrap()
            .unwrap();
        let utility = client
            .connection()
            .get_property(
                false,
                xid,
                client_atom(client, b"_NET_WM_WINDOW_TYPE"),
                AtomEnum::ATOM,
                0,
                8,
            )
            .unwrap()
            .reply()
            .unwrap();
        let utility_atom = client_atom(client, b"_NET_WM_WINDOW_TYPE_UTILITY");
        assert!(
            utility
                .value32()
                .is_some_and(|mut atoms| atoms.any(|a| a == utility_atom)),
            "{trigger}: shelf must be a utility window"
        );
    }

    fn client_atom(client: &X11Client, name: &[u8]) -> u32 {
        client
            .connection()
            .intern_atom(false, name)
            .unwrap()
            .reply()
            .unwrap()
            .atom
    }

    /// Run under Xvfb with `GDK_BACKEND=x11`:
    /// `cargo test -p entropy-app overlay::float_shelf_tests -- --ignored`.
    ///
    /// Drives exactly what the daemon drives for Float Shelf: hold mode
    /// (`show_at` then `release` over the wedge) and drag mode (armed drag, Alt
    /// switches to Actions, readiness gate, then the drop), and checks the
    /// shelf maps beside the pointer and outlives the overlay.
    #[test]
    #[ignore = "requires an isolated X11 display (Xvfb)"]
    fn float_shelf_appears_near_pointer_from_hold_and_drag_and_outlives_overlay() {
        adw::init().expect("GTK/X11 display");
        let app = adw::Application::new(
            Some("dev.entropy.FloatShelfSmoke"),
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
        let directory = tempfile::tempdir().expect("tempdir");
        let file = directory.path().join("shelved.txt");
        std::fs::write(&file, b"entropy\n").expect("write file");
        let paths = vec![file];
        let detected = detect_files_helper(&paths);
        assert_eq!(detected.len(), 1);
        let client = X11Client::connect().expect("x11");

        // The Float Shelf wedge sits up and to the right of the wheel centre.
        let float_wedge = |(x, y): (i32, i32)| (x + 78, y - 39);

        // Hold mode: select, hold Alt, release over the Float Shelf wedge.
        let anchor = (640, 420);
        warp_pointer(&client, anchor);
        session.show_at(
            anchor.0,
            anchor.1,
            WheelCategory::FileActions,
            &paths,
            &detected,
        );
        settle(1500);
        session.reposition(anchor.0, anchor.1);
        settle(500);
        let release_point = float_wedge(anchor);
        warp_pointer(&client, release_point);
        assert_eq!(
            session.release(release_point.0, release_point.1),
            Some(WheelAction::FileAction(FileManagementAction::Float)),
            "releasing over the Float Shelf wedge must run Float Shelf"
        );
        settle(1500);
        assert!(!session.window.is_visible(), "overlay must hide on action");
        assert_shelf_at(&client, release_point, "hold");
        // The shelf is its own window: later overlay hides never close it.
        session.cancel();
        settle(300);
        assert_shelf_at(&client, release_point, "hold after overlay cancel");
        crate::floating_shelf::window().expect("shelf").close();
        settle(300);

        // Drag mode: armed on Conversion, Alt tap switches to Actions, the
        // XDND readiness gate must accept the wedge, and the drop runs it.
        let anchor = (500, 600);
        warp_pointer(&client, anchor);
        session.begin_drag_at(anchor.0, anchor.1, WheelCategory::Conversion);
        session.set_drag_paths(paths.clone(), detected.clone());
        settle(1000);
        session.switch_category(WheelCategory::FileActions);
        settle(1500);
        session.reposition(anchor.0, anchor.1);
        settle(500);
        let drop_point = float_wedge(anchor);
        warp_pointer(&client, drop_point);
        session.update_root_pointer(drop_point.0, drop_point.1);
        assert!(
            session.drag_action_ready(),
            "the Float Shelf wedge must accept a drag drop"
        );
        assert!(
            session.drop_paths(drop_point.0, drop_point.1, paths),
            "dropping on the Float Shelf wedge must be accepted"
        );
        settle(1500);
        assert!(!session.window.is_visible(), "overlay must hide on drop");
        assert_shelf_at(&client, drop_point, "drag");
        crate::floating_shelf::window().expect("shelf").close();
        settle(300);
    }
}
